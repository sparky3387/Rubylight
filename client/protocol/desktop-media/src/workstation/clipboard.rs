//! Work clipboard adapter bridging `nightjar_core::work_clipboard` (UTF-8 text
//! up to 1 MiB UTF-16, RGBA8 images up to 32 MiB, and display-only file offers)
//! with live SDL3 OS clipboard (`SDL_GetClipboardText`/`SDL_SetClipboardText`
//! and `SDL_GetClipboardData`/`SDL_SetClipboardData` PNG/BMP codecs), revision
//! tracking, echo suppression, live grant + capability gating, and immediate
//! zeroizing wipe on revoke, detach, handoff, focus loss, or drop.
//!
//! File offers carry only display names and opaque share/source/version/hash
//! metadata—never filesystem paths—and always require explicit user acceptance
//! before starting a [`nightjar_core::work_files::Transfer`].

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CStr;
use std::fmt;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use image::RgbaImage;
use nightjar_core::work_clipboard::{
    Access, Error as ClipboardError, FileEntry, Format, Item, Revision,
};
use rubylight_protocol::clipboard_sync::content_hash_rgba;
use sdl3_sys::everything::*;

use super::{volatile_zero_bytes, volatile_zero_bytes_vec_full, volatile_zero_string};

/// Maximum UTF-16 byte size for Work clipboard text (including terminating NUL), matching `RWCB` v1.
pub const MAX_TEXT_UTF16_BYTES: usize = 1024 * 1024;
/// Maximum valid UTF-8 byte length that can encode into `<= MAX_TEXT_UTF16_BYTES` of UTF-16
/// (worst case is 3-byte BMP characters -> 2 UTF-16 bytes each, minus 2 bytes for the NUL).
const MAX_UTF8_BYTES_FOR_UTF16_CAP: usize = (MAX_TEXT_UTF16_BYTES / 2 - 1) * 3;
/// Maximum width or height for a Work clipboard RGBA8 image, matching `RWCB` v1.
pub const MAX_IMAGE_SIDE: u32 = 16_384;
/// Maximum RGBA8 pixel byte size for a Work clipboard image (32 MiB), matching `RWCB` v1.
pub const MAX_IMAGE_RGBA_BYTES: usize = 32 * 1024 * 1024;
/// Upper bound on encoded OS clipboard image bytes read from SDL before header inspection
/// (generously accommodates uncompressed 32 MiB BMP + V5 header).
const MAX_ENCODED_OS_IMAGE_BYTES: usize = MAX_IMAGE_RGBA_BYTES + 1024 * 1024;
/// Upper bound on `image` decoder scratch + RGBA8 allocation (32 MiB image + 8 MiB headroom).
const MAX_DECODER_ALLOC_BYTES: u64 = (MAX_IMAGE_RGBA_BYTES as u64) + 8 * 1024 * 1024;

#[cfg(windows)]
const WORK_IMAGE_WRITE_MIME: &CStr = c"image/bmp";
#[cfg(not(windows))]
const WORK_IMAGE_WRITE_MIME: &CStr = c"image/png";

const BMP_FILE_HEADER_LEN: usize = 14;
const BMP_BI_RGB: u32 = 0;
const BMP_BI_BITFIELDS: u32 = 3;
const BMP_V3_HEADER_LEN: usize = 56;
const BMP_V4_HEADER_LEN: usize = 108;

/// Validates that raw UTF-8 clipboard bytes are valid UTF-8 without embedded NULs and fit
/// within `MAX_TEXT_UTF16_BYTES` (1 MiB including terminating UTF-16 NUL) BEFORE cloning.
pub fn validate_utf8_text_within_utf16_limit(raw: &[u8]) -> Result<&str, &'static str> {
    if raw.len() > MAX_UTF8_BYTES_FOR_UTF16_CAP {
        return Err("clipboard text exceeds 1 MiB UTF-16 limit");
    }
    let text = std::str::from_utf8(raw).map_err(|_| "clipboard text is not valid UTF-8")?;
    let mut utf16_bytes = 2usize; // terminating UTF-16 NUL
    for ch in text.chars() {
        if ch == '\0' {
            return Err("clipboard text contains embedded NUL");
        }
        utf16_bytes = utf16_bytes
            .checked_add(ch.len_utf16() * 2)
            .ok_or("clipboard text exceeds 1 MiB UTF-16 limit")?;
        if utf16_bytes > MAX_TEXT_UTF16_BYTES {
            return Err("clipboard text exceeds 1 MiB UTF-16 limit");
        }
    }
    Ok(text)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TextFingerprint {
    len: usize,
    h1: u64,
    h2: u64,
}

fn text_fingerprint(text: &str) -> TextFingerprint {
    let mut h1 = 0xcbf2_9ce4_8422_2325u64;
    let mut h2 = 0x8422_2325_cbf2_9ce4u64;
    for &b in text.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 = h2.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(b);
    }
    TextFingerprint {
        len: text.len(),
        h1,
        h2,
    }
}

// The OS clipboard and its history outlive a Work runtime. Keep only bounded fingerprints
// in this process, so a delayed update cannot send a code through a later Work or game stream.
static COPIED_INVITES: Mutex<VecDeque<TextFingerprint>> = Mutex::new(VecDeque::new());

pub(crate) fn remember_browser_code(code: &str) {
    let fp = text_fingerprint(code);
    let mut recent = COPIED_INVITES.lock().unwrap_or_else(|e| e.into_inner());
    recent.retain(|prev| *prev != fp);
    recent.push_front(fp);
    recent.truncate(32);
}

pub(crate) fn exclude_browser_code(mut text: String) -> String {
    if !text.is_empty() && text.len() <= rubylight_native_api::workstation::MAX_ATTACHMENT_BYTES {
        let fp = text_fingerprint(&text);
        if COPIED_INVITES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&fp)
        {
            wipe_string(&mut text);
        }
    }
    text
}

/// Platform OS clipboard read/write interface for Workstation Mode.
pub trait WorkClipboardBackend {
    /// Reads current UTF-8 text from the local OS clipboard, if any.
    fn get_text(&self) -> Result<Option<String>, String>;
    /// Writes UTF-8 text to the local OS clipboard.
    fn set_text(&mut self, text: &str) -> Result<(), String>;
    /// Reads current image from the local OS clipboard as validated RGBA8 pixels, if any.
    fn get_image_rgba(&self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        Ok(None)
    }
    /// Writes a validated RGBA8 image to the local OS clipboard.
    fn set_image_rgba(&mut self, _width: u32, _height: u32, _rgba: &[u8]) -> Result<(), String> {
        Ok(())
    }
    /// Notifies the backend that the OS reported a clipboard change event (e.g.
    /// `SDL_EVENT_CLIPBOARD_UPDATE`) so ownership tracking drops when another app copies.
    fn note_external_clipboard_update(&mut self) {}
    /// Monotonic counter incremented whenever an external (non-Workstation) local OS
    /// clipboard update is observed (H5: tracks local copy ordering even in receive-only mode).
    fn local_change_seq(&self) -> u64 {
        0
    }
    /// Returns true if the OS clipboard still holds content published by this Workstation
    /// session (and has not been replaced by another local application).
    fn owns_current_os_clipboard(&self) -> bool {
        false
    }
    /// Clears any local session bridge state on teardown or revocation, wiping the OS
    /// clipboard ONLY if it is still owned by Workstation.
    fn clear_session_state(&mut self) {}
}

struct ZeroizingClipboardImage {
    mime: &'static CStr,
    data: Vec<u8>,
    live: Arc<AtomicBool>,
}

impl Drop for ZeroizingClipboardImage {
    fn drop(&mut self) {
        self.live.store(false, Ordering::SeqCst);
        volatile_zero_bytes_vec_full(&mut self.data);
    }
}

#[derive(Default)]
enum SdlPublishedOwnership {
    #[default]
    None,
    Text(TextFingerprint),
    Image {
        live: Arc<AtomicBool>,
    },
}

/// Live SDL3 OS clipboard backend supporting full UTF-8 text (up to 1 MiB UTF-16)
/// and RGBA8 images (up to 32 MiB) via `SDL_SetClipboardData` / `SDL_GetClipboardData`,
/// tracking OS clipboard ownership so teardown never wipes another application's newer
/// clipboard content, and volatile-zeroizing encoded buffers on wipe or drop.
#[derive(Default)]
pub struct SdlWorkClipboard {
    published: SdlPublishedOwnership,
    pending_self_updates: u32,
    local_change_seq: u64,
}

impl SdlWorkClipboard {
    pub fn new() -> Self {
        Self::default()
    }
}

impl WorkClipboardBackend for SdlWorkClipboard {
    fn get_text(&self) -> Result<Option<String>, String> {
        // SAFETY: SDL clipboard APIs require video subsystem initialization on the main thread.
        unsafe {
            if SDL_WasInit(SDL_INIT_VIDEO) == 0 {
                return Ok(None);
            }
            if !SDL_HasClipboardText() {
                return Ok(None);
            }
            let ptr = SDL_GetClipboardText();
            if ptr.is_null() {
                return Err(crate::sdl::error());
            }
            // M4: enforce the 1 MiB UTF-16 byte cap BEFORE cloning the SDL text buffer,
            // and volatile-zeroize the SDL-owned copy BEFORE calling `SDL_free`.
            let len = CStr::from_ptr(ptr).to_bytes().len();
            let raw = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), len);
            let owned = validate_utf8_text_within_utf16_limit(raw)
                .ok()
                .map(str::to_owned);
            volatile_zero_bytes(raw);
            SDL_free(ptr.cast());
            Ok(owned)
        }
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        validate_utf8_text_within_utf16_limit(text.as_bytes()).map_err(str::to_owned)?;
        // SAFETY: SDL clipboard APIs require video subsystem initialization on the main thread.
        unsafe {
            if SDL_WasInit(SDL_INIT_VIDEO) == 0 {
                return Ok(());
            }
        }
        // M4: build a manually zeroized NUL-terminated buffer instead of an unzeroized `CString`.
        let mut nul_buf = build_zeroizable_nul_buffer(text)?;
        // SAFETY: `nul_buf` is a valid NUL-terminated UTF-8 buffer copied by SDL3 on the main thread.
        let ok = unsafe { SDL_SetClipboardText(nul_buf.as_ptr().cast()) };
        volatile_zero_bytes_vec_full(&mut nul_buf);
        if ok {
            self.published = SdlPublishedOwnership::Text(text_fingerprint(text));
            self.pending_self_updates = self.pending_self_updates.saturating_add(1);
            Ok(())
        } else {
            Err(crate::sdl::error())
        }
    }

    fn get_image_rgba(&self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        #[cfg(any(target_os = "ios", target_os = "tvos"))]
        {
            return Ok(None);
        }
        #[cfg(not(any(target_os = "ios", target_os = "tvos")))]
        {
            // SAFETY: SDL clipboard APIs require video subsystem initialization on the main thread.
            unsafe {
                if SDL_WasInit(SDL_INIT_VIDEO) == 0 {
                    return Ok(None);
                }
            }
            for (mime, is_png) in [(c"image/png", true), (c"image/bmp", false)] {
                // SAFETY: NUL-terminated static MIME types; SDL returns a heap buffer of `size`
                // bytes that is copied (within `MAX_ENCODED_OS_IMAGE_BYTES`) and freed with `SDL_free`.
                let raw = unsafe {
                    if !SDL_HasClipboardData(mime.as_ptr()) {
                        continue;
                    }
                    SDL_ClearError();
                    let mut size = 0usize;
                    let data = SDL_GetClipboardData(mime.as_ptr(), &mut size);
                    if data.is_null() {
                        let err = crate::sdl::error();
                        return Err(if err.is_empty() {
                            "the clipboard image could not be opened".into()
                        } else {
                            err
                        });
                    }
                    if size == 0 || size > MAX_ENCODED_OS_IMAGE_BYTES {
                        // M4: volatile-zeroize the SDL-owned buffer BEFORE calling `SDL_free`.
                        if size > 0 {
                            let raw_slice = std::slice::from_raw_parts_mut(data.cast::<u8>(), size);
                            volatile_zero_bytes(raw_slice);
                        }
                        SDL_free(data);
                        return Ok(None);
                    }
                    let raw_slice = std::slice::from_raw_parts_mut(data.cast::<u8>(), size);
                    let bytes = raw_slice.to_vec();
                    // M4: volatile-zeroize the SDL-owned clipboard image buffer BEFORE `SDL_free`.
                    volatile_zero_bytes(raw_slice);
                    SDL_free(data);
                    bytes
                };
                let mut raw = raw;
                let decoded = decode_os_clipboard_image(&raw, is_png);
                volatile_zero_bytes_vec_full(&mut raw);
                return match decoded {
                    Ok(image) => Ok(Some(image)),
                    Err(_) => Ok(None),
                };
            }
            Ok(None)
        }
    }

    fn set_image_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
        #[cfg(any(target_os = "ios", target_os = "tvos"))]
        {
            let _ = (width, height, rgba);
            return Ok(());
        }
        #[cfg(not(any(target_os = "ios", target_os = "tvos")))]
        {
            // SAFETY: SDL clipboard APIs require video subsystem initialization on the main thread.
            unsafe {
                if SDL_WasInit(SDL_INIT_VIDEO) == 0 {
                    return Ok(());
                }
            }
            let encoded = encode_rgba_for_os_clipboard(width, height, rgba, cfg!(windows))?;
            let live = Arc::new(AtomicBool::new(true));
            let payload = ZeroizingClipboardImage {
                mime: WORK_IMAGE_WRITE_MIME,
                data: encoded,
                live: Arc::clone(&live),
            };

            unsafe extern "C" fn provide(
                userdata: *mut std::ffi::c_void,
                mime: *const std::ffi::c_char,
                size: *mut usize,
            ) -> *const std::ffi::c_void {
                // SAFETY: `userdata` is `Handed<ZeroizingClipboardImage>` allocated by `hand_over`
                // and remains alive and immutable until SDL invokes `cleanup`.
                let image = unsafe {
                    &(*userdata.cast::<crate::clipboard::Handed<ZeroizingClipboardImage>>()).value
                };
                // SAFETY: `mime` is checked non-null and SDL passes a NUL-terminated MIME string;
                // `size` is a valid out-pointer provided by SDL's `SDL_ClipboardDataCallback` contract.
                let matches_mime = !mime.is_null() && unsafe { CStr::from_ptr(mime) } == image.mime;
                if !matches_mime {
                    // SAFETY: `size` is a valid non-null out-pointer provided by SDL3.
                    unsafe { *size = 0 };
                    return std::ptr::null();
                }
                // SAFETY: `size` is a valid non-null out-pointer provided by SDL3.
                unsafe { *size = image.data.len() };
                image.data.as_ptr().cast()
            }

            let types = [payload.mime.as_ptr()];
            let mut error = String::new();
            let set = crate::clipboard::hand_over(
                payload,
                |userdata| {
                    // SAFETY: valid callbacks and NUL-terminated MIME types; SDL frees `userdata`
                    // through `cleanup`, running `ZeroizingClipboardImage::drop` to volatile-zero
                    // pixel bytes and flip `live` to false when another app replaces the clipboard.
                    let ok = unsafe {
                        SDL_SetClipboardData(
                            Some(provide),
                            Some(crate::clipboard::cleanup::<ZeroizingClipboardImage>),
                            userdata,
                            types.as_ptr(),
                            types.len(),
                        )
                    };
                    if !ok {
                        error = crate::sdl::error();
                    }
                    ok
                },
                // SAFETY: main thread, same as `SDL_SetClipboardData`.
                || unsafe {
                    SDL_ClearClipboardData();
                },
            );
            if set {
                self.published = SdlPublishedOwnership::Image { live };
                self.pending_self_updates = self.pending_self_updates.saturating_add(1);
                Ok(())
            } else if error.is_empty() {
                Err("the clipboard image could not be set".into())
            } else {
                Err(error)
            }
        }
    }

    fn note_external_clipboard_update(&mut self) {
        if self.pending_self_updates > 0 {
            self.pending_self_updates -= 1;
            return;
        }
        // An external application updated the OS clipboard; relinquish ownership and advance
        // the monotonic local-change sequence (H5) so receive-only mode never clobbers it.
        self.published = SdlPublishedOwnership::None;
        self.local_change_seq = self.local_change_seq.saturating_add(1);
    }

    fn local_change_seq(&self) -> u64 {
        self.local_change_seq
    }

    fn owns_current_os_clipboard(&self) -> bool {
        match &self.published {
            SdlPublishedOwnership::None => false,
            SdlPublishedOwnership::Image { live } => live.load(Ordering::SeqCst),
            SdlPublishedOwnership::Text(expected_fp) => {
                // SAFETY: SDL clipboard queries run on the main thread when video is initialized.
                let video_ready = unsafe { SDL_WasInit(SDL_INIT_VIDEO) != 0 };
                if !video_ready {
                    return false;
                }
                // If an image is now present, our text no longer owns the clipboard.
                // SAFETY: static NUL-terminated MIME literals on initialized SDL video thread.
                let has_image = unsafe {
                    SDL_HasClipboardData(c"image/png".as_ptr())
                        || SDL_HasClipboardData(c"image/bmp".as_ptr())
                };
                if has_image {
                    return false;
                }
                match self.get_text() {
                    Ok(Some(mut current)) => {
                        let matches = text_fingerprint(&current) == *expected_fp;
                        volatile_zero_string(&mut current);
                        matches
                    }
                    _ => false,
                }
            }
        }
    }

    fn clear_session_state(&mut self) {
        let still_owned = self.owns_current_os_clipboard();
        self.published = SdlPublishedOwnership::None;
        self.pending_self_updates = 0;
        if still_owned {
            // SAFETY: clear OS clipboard ONLY when Workstation still owns the current selection,
            // never wiping a newer unrelated local clipboard owned by another application.
            unsafe {
                if SDL_WasInit(SDL_INIT_VIDEO) != 0 {
                    SDL_ClearClipboardData();
                }
            }
        }
    }
}

impl Drop for SdlWorkClipboard {
    fn drop(&mut self) {
        self.clear_session_state();
    }
}

/// Validates RGBA8 image dimensions and byte count against `RWCB` v1 bounds
/// (`1..=16_384` per side, `<= 32 MiB` total RGBA8 bytes).
pub fn validate_rgba_bounds(width: u32, height: u32, rgba_len: usize) -> Result<usize, String> {
    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err("clipboard image dimensions are outside allowed bounds".into());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "clipboard image byte size overflow".to_owned())?;
    if expected > MAX_IMAGE_RGBA_BYTES {
        return Err("clipboard image exceeds 32 MiB RGBA limit".into());
    }
    if rgba_len != expected {
        return Err("clipboard image byte length does not match dimensions".into());
    }
    Ok(expected)
}

/// Encodes validated RGBA8 pixels into either 32-bit `BITMAPV5HEADER` BMP (Windows)
/// or PNG (Unix/macOS) suitable for `SDL_SetClipboardData`.
pub fn encode_rgba_for_os_clipboard(
    width: u32,
    height: u32,
    rgba: &[u8],
    prefer_bmp: bool,
) -> Result<Vec<u8>, String> {
    validate_rgba_bounds(width, height, rgba.len())?;
    if prefer_bmp {
        Ok(encode_bmp_v5(width, height, rgba))
    } else {
        let img = RgbaImage::from_raw(width, height, rgba.to_vec())
            .ok_or_else(|| "clipboard image buffer shape mismatch".to_owned())?;
        let mut png = Vec::new();
        let res = img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png);
        let mut raw = img.into_raw();
        volatile_zero_bytes(&mut raw);
        raw.clear();
        res.map_err(|e| e.to_string())?;
        Ok(png)
    }
}

struct ZeroizingCow<'a>(std::borrow::Cow<'a, [u8]>);

impl ZeroizingCow<'_> {
    fn as_slice(&self) -> &[u8] {
        self.0.as_ref()
    }
}

impl Drop for ZeroizingCow<'_> {
    fn drop(&mut self) {
        if let std::borrow::Cow::Owned(ref mut buf) = self.0 {
            volatile_zero_bytes(buf);
            buf.clear();
        }
    }
}

fn clipboard_image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODER_ALLOC_BYTES);
    limits
}

/// Decodes an OS clipboard PNG or BMP image into validated RGBA8 pixels while enforcing
/// explicit `image::Limits` dimension and allocation bounds BEFORE full decode, preserving
/// explicit BMP alpha masks, and volatile-zeroizing intermediate buffers on every exit path.
pub fn decode_os_clipboard_image(
    bytes: &[u8],
    is_png: bool,
) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.is_empty() || bytes.len() > MAX_ENCODED_OS_IMAGE_BYTES {
        return Err("clipboard image payload is empty or exceeds size limit".into());
    }
    let format = if is_png {
        image::ImageFormat::Png
    } else {
        image::ImageFormat::Bmp
    };
    let adjusted = ZeroizingCow(if is_png {
        std::borrow::Cow::Borrowed(bytes)
    } else {
        bmp_pixels_where_they_are(bytes)
    });
    let mut dim_reader = image::ImageReader::with_format(Cursor::new(adjusted.as_slice()), format);
    dim_reader.limits(clipboard_image_limits());
    let (width, height) = dim_reader.into_dimensions().map_err(|e| e.to_string())?;
    let expected_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "clipboard image byte size overflow".to_owned())?;
    let expected = validate_rgba_bounds(width, height, expected_bytes)?;

    let mut decode_reader =
        image::ImageReader::with_format(Cursor::new(adjusted.as_slice()), format);
    decode_reader.limits(clipboard_image_limits());
    let mut img = decode_reader
        .decode()
        .map_err(|e| e.to_string())?
        .into_rgba8();
    if !is_png {
        let explicit_alpha = bmp_declares_explicit_alpha_mask(adjusted.as_slice());
        bmp_reserved_byte_alpha(adjusted.as_slice(), &mut img, explicit_alpha);
        // Only promote all-zero alpha to opaque 255 for legacy 32-bit BI_RGB bitmaps that
        // do NOT declare an explicit alpha channel mask (preserving intentional transparency).
        if !explicit_alpha && img.pixels().all(|p| p[3] == 0) {
            img.pixels_mut().for_each(|p| p[3] = 255);
        }
    }
    let (w, h) = img.dimensions();
    let mut rgba = img.into_raw();
    if w != width || h != height || rgba.len() != expected {
        volatile_zero_bytes(&mut rgba);
        rgba.clear();
        return Err("decoded clipboard image byte length mismatch".into());
    }
    Ok((w, h, rgba))
}

fn u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    Some(u32::from_le_bytes(buf.get(offset..end)?.try_into().ok()?))
}

fn bmp_declares_explicit_alpha_mask(bmp: &[u8]) -> bool {
    let Some(header_size) = u32_le(bmp, BMP_FILE_HEADER_LEN).and_then(|v| usize::try_from(v).ok())
    else {
        return false;
    };
    if header_size < BMP_V3_HEADER_LEN {
        return false;
    }
    // `bV3AlphaMask` / `bV4AlphaMask` sits at DIB header offset 52 (`file_header + 52`).
    u32_le(bmp, BMP_FILE_HEADER_LEN + 52).is_some_and(|mask| mask != 0)
}

fn bmp_pixels_where_they_are(bmp: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let (Some(offset), Some(header), Some(compression)) = (
        u32_le(bmp, 10),
        u32_le(bmp, BMP_FILE_HEADER_LEN),
        u32_le(bmp, BMP_FILE_HEADER_LEN + 16),
    ) else {
        return bmp.into();
    };
    let (Ok(offset_usize), Ok(header_usize)) = (usize::try_from(offset), usize::try_from(header))
    else {
        return bmp.into();
    };
    let Some(header_end) = BMP_FILE_HEADER_LEN.checked_add(header_usize) else {
        return bmp.into();
    };
    let Some(header_end_plus_12) = header_end.checked_add(12) else {
        return bmp.into();
    };
    let Ok(header_end_u32) = u32::try_from(header_end) else {
        return bmp.into();
    };
    if compression != BMP_BI_BITFIELDS
        || header_usize < BMP_V4_HEADER_LEN
        || offset_usize != header_end_plus_12
    {
        return bmp.into();
    }
    let Some(masks) = bmp.get(BMP_FILE_HEADER_LEN + 40..BMP_FILE_HEADER_LEN + 52) else {
        return bmp.into();
    };
    if bmp.get(header_end..header_end_plus_12) == Some(masks) {
        return bmp.into();
    }
    let mut moved = bmp.to_vec();
    moved[10..14].copy_from_slice(&header_end_u32.to_le_bytes());
    moved.into()
}

fn bmp_reserved_byte_alpha(bmp: &[u8], image: &mut RgbaImage, explicit_alpha: bool) {
    let (Some(offset), Some(height)) = (u32_le(bmp, 10), u32_le(bmp, BMP_FILE_HEADER_LEN + 8))
    else {
        return;
    };
    let bits = bmp.get(BMP_FILE_HEADER_LEN + 14..BMP_FILE_HEADER_LEN + 16);
    if bits != Some(&32u16.to_le_bytes()[..])
        || u32_le(bmp, BMP_FILE_HEADER_LEN + 16) != Some(BMP_BI_RGB)
    {
        return;
    }
    let (width, rows) = image.dimensions();
    let (Ok(offset_usize), Ok(width_usize), Ok(rows_usize)) = (
        usize::try_from(offset),
        usize::try_from(width),
        usize::try_from(rows),
    ) else {
        return;
    };
    let Some(stride) = width_usize.checked_mul(4) else {
        return;
    };
    let Some(pixel_bytes) = stride.checked_mul(rows_usize) else {
        return;
    };
    let Some(pixels) = bmp.get(offset_usize..).and_then(|p| p.get(..pixel_bytes)) else {
        return;
    };
    if stride == 0 || (!explicit_alpha && pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0)) {
        return;
    }
    let top_down = (height as i32) < 0;
    for (n, row) in pixels.chunks_exact(stride).enumerate() {
        let y = if top_down { n } else { rows_usize - 1 - n };
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            image.get_pixel_mut(x as u32, y as u32)[3] = p[3];
        }
    }
}

fn encode_bmp_v5(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    const V5_HEADER: u32 = 124;
    let file_header = BMP_FILE_HEADER_LEN as u32;
    let pixels = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(4))
        .expect("validated RGBA8 bounds fit in u32");
    let header_total = file_header + V5_HEADER;
    let total_bytes = header_total
        .checked_add(pixels)
        .expect("validated BMP byte length fits in u32");
    let mut out = Vec::with_capacity(total_bytes as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total_bytes.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&header_total.to_le_bytes());
    out.extend_from_slice(&V5_HEADER.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&BMP_BI_RGB.to_le_bytes());
    out.extend_from_slice(&pixels.to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for mask in [0u32, 0, 0, 0xff00_0000] {
        out.extend_from_slice(&mask.to_le_bytes());
    }
    out.extend_from_slice(b"BGRs");
    out.extend_from_slice(&[0; 36 + 12]);
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&[0; 12]);
    let stride = (width as usize).saturating_mul(4);
    for row in rgba.chunks_exact(stride).rev() {
        for p in row.as_chunks::<4>().0 {
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    out
}

fn wipe_string(s: &mut String) {
    volatile_zero_string(s);
}

/// Builds a NUL-terminated UTF-8 byte buffer that can be volatile-zeroized before drop (M4).
fn build_zeroizable_nul_buffer(text: &str) -> Result<Vec<u8>, String> {
    if text.as_bytes().contains(&0) {
        return Err("clipboard text contains embedded NUL".to_owned());
    }
    let mut buf = Vec::with_capacity(text.len() + 1);
    buf.extend_from_slice(text.as_bytes());
    buf.push(0);
    Ok(buf)
}

/// Lifecycle state of an inbound clipboard file offer (H8): stays actionable until the host
/// confirms file channel negotiation, and reverts cleanly with an error detail on rejection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileOfferState {
    #[default]
    Pending,
    Negotiating,
    Accepted,
    Failed {
        detail: String,
    },
}

/// Pending workstation file offer awaiting explicit user acceptance.
/// Redacts file names in `Debug` and zeroizes buffers on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingFileOffer {
    pub offer_id: u64,
    pub share: u64,
    pub source: u64,
    pub version: u64,
    pub size: u64,
    pub sha256: [u8; 32],
    pub name: String,
    pub accepted: bool,
    pub state: FileOfferState,
}

impl fmt::Debug for PendingFileOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingFileOffer")
            .field("offer_id", &self.offer_id)
            .field("share", &self.share)
            .field("source", &self.source)
            .field("version", &self.version)
            .field("size", &self.size)
            .field("accepted", &self.accepted)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Drop for PendingFileOffer {
    fn drop(&mut self) {
        wipe_string(&mut self.name);
        volatile_zero_bytes(&mut self.sha256);
        if let FileOfferState::Failed { detail } = &mut self.state {
            wipe_string(detail);
        }
    }
}

/// Decoded clipboard payload published to or read from the local desktop OS.
/// Redacts sensitive text/pixels in `Debug` and zeroizes all heap buffers on `Drop`.
#[derive(Clone, PartialEq, Eq)]
pub enum DesktopClipboardPayload {
    Text(String),
    RgbaImage {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    FileOffers(Vec<PendingFileOffer>),
}

impl fmt::Debug for DesktopClipboardPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f
                .debug_struct("Text")
                .field("bytes", &text.len())
                .finish_non_exhaustive(),
            Self::RgbaImage {
                width,
                height,
                rgba,
            } => f
                .debug_struct("RgbaImage")
                .field("width", width)
                .field("height", height)
                .field("bytes", &rgba.len())
                .finish_non_exhaustive(),
            Self::FileOffers(offers) => f
                .debug_struct("FileOffers")
                .field("count", &offers.len())
                .finish_non_exhaustive(),
        }
    }
}

impl DesktopClipboardPayload {
    /// Returns the wire clipboard [`Format`] corresponding to this payload.
    pub fn format(&self) -> Format {
        match self {
            Self::Text(_) => Format::Text,
            Self::RgbaImage { .. } => Format::Image,
            Self::FileOffers(_) => Format::Files,
        }
    }

    fn wipe(&mut self) {
        match self {
            Self::Text(text) => wipe_string(text),
            Self::RgbaImage { rgba, .. } => {
                volatile_zero_bytes_vec_full(rgba);
            }
            Self::FileOffers(offers) => {
                offers.clear();
            }
        }
    }

    fn into_item(mut self) -> Item {
        match &mut self {
            Self::Text(text) => Item::Text(std::mem::take(text)),
            Self::RgbaImage {
                width,
                height,
                rgba,
            } => Item::Image {
                width: *width,
                height: *height,
                rgba: std::mem::take(rgba),
            },
            Self::FileOffers(offers) => {
                let entries = std::mem::take(offers)
                    .into_iter()
                    .map(|mut offer| FileEntry {
                        share: offer.share,
                        source: offer.source,
                        version: offer.version,
                        size: offer.size,
                        sha256: offer.sha256,
                        name: std::mem::take(&mut offer.name),
                    })
                    .collect();
                Item::Files(entries)
            }
        }
    }
}

impl Drop for DesktopClipboardPayload {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// Single active clipboard selection identity across formats (text vs image) for
/// accurate echo suppression without text -> image -> same-text false suppression.
enum LastSyncedSelection {
    Text(String),
    Image { hash: u64, width: u32, height: u32 },
}

impl LastSyncedSelection {
    fn wipe(&mut self) {
        if let Self::Text(text) = self {
            wipe_string(text);
        }
    }
}

impl Drop for LastSyncedSelection {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// Stateful desktop adapter for the private Work clipboard channel.
pub struct WorkClipboardAdapter {
    access: Access,
    clipboard_image_capability: bool,
    local_revision: u64,
    next_offer_id: u64,
    pending_offers: BTreeMap<u64, PendingFileOffer>,
    last_received: Option<DesktopClipboardPayload>,
    /// True when an inbound remote text or RGBA image payload has not yet been written to the OS clipboard.
    pending_os_publish: bool,
    /// Monotonic local/remote clipboard ordering sequence (H5: prevents stale inbound updates
    /// from overwriting a newer local copy even in receive-only mode where `access.write == false`).
    event_seq: u64,
    last_local_update_seq: u64,
    pending_inbound_seq: Option<u64>,
    /// Single active selection identity synchronized across the OS boundary (loop prevention).
    last_synced: Option<LastSyncedSelection>,
    /// Revision at which the last OS clipboard payload was synchronized.
    last_synced_revision: Option<Revision>,
}

impl Default for WorkClipboardAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkClipboardAdapter {
    pub fn new() -> Self {
        Self {
            access: Access::default(),
            clipboard_image_capability: false,
            local_revision: 1,
            next_offer_id: 1,
            pending_offers: BTreeMap::new(),
            last_received: None,
            pending_os_publish: false,
            event_seq: 0,
            last_local_update_seq: 0,
            pending_inbound_seq: None,
            last_synced: None,
            last_synced_revision: None,
        }
    }

    fn next_event_seq(&mut self) -> u64 {
        self.event_seq = self.event_seq.saturating_add(1);
        self.event_seq
    }

    /// Records that the local user updated the OS clipboard (even in receive-only mode),
    /// immediately discarding any older staged inbound clipboard item so a stale remote
    /// paste can never overwrite a newer local copy (H5).
    pub fn note_local_clipboard_change(&mut self) {
        let seq = self.next_event_seq();
        self.last_local_update_seq = seq;
        if self.pending_inbound_seq.is_some_and(|in_seq| in_seq < seq) {
            self.discard_pending_inbound();
        }
    }

    /// A deliberate local browser-code copy supersedes pending inbound text, but does
    /// not count as a Work clipboard item or require remote clipboard grants.
    pub fn copy_browser_code<B: WorkClipboardBackend + ?Sized>(
        &mut self,
        backend: &mut B,
        code: &str,
    ) -> Result<(), String> {
        remember_browser_code(code);
        backend.set_text(code)?;
        self.note_local_clipboard_change();
        Ok(())
    }

    pub fn access(&self) -> Access {
        self.access
    }

    pub fn clipboard_image_capability(&self) -> bool {
        self.clipboard_image_capability
    }

    /// Updates whether the connected host advertises `capabilities.clipboard_image`.
    /// When revoked/disabled, immediately wipes any staged inbound image payload.
    pub fn set_clipboard_image_capability(&mut self, enabled: bool) {
        self.clipboard_image_capability = enabled;
        if !enabled {
            if matches!(
                self.last_received,
                Some(DesktopClipboardPayload::RgbaImage { .. })
            ) {
                self.pending_os_publish = false;
                if let Some(mut old) = self.last_received.take() {
                    old.wipe();
                }
            }
            if matches!(self.last_synced, Some(LastSyncedSelection::Image { .. })) {
                self.replace_last_synced(None);
            }
        }
    }

    /// Updates the local clipboard consent ceiling (caller must intersect with host grants).
    pub fn set_access(&mut self, access: Access) {
        self.access = access;
        if !access.read {
            self.pending_os_publish = false;
            if let Some(mut old) = self.last_received.take() {
                old.wipe();
            }
        }
        if !access.files_read {
            self.pending_offers.clear();
        }
        if !access.read && !access.write {
            self.clear_staged();
        }
    }

    pub fn current_revision(&self) -> Revision {
        Revision::new(self.local_revision.max(1)).expect("nonzero local revision")
    }

    /// Revision at which the last OS clipboard item was synchronized, if any.
    pub fn last_synced_revision(&self) -> Option<Revision> {
        self.last_synced_revision
    }

    /// Advances and returns the next local clipboard revision (e.g. on local copy or paste).
    pub fn bump_revision(&mut self) -> Result<Revision, ClipboardError> {
        let next = self
            .local_revision
            .checked_add(1)
            .ok_or(ClipboardError::Stale)?;
        self.local_revision = next;
        Revision::new(next).ok_or(ClipboardError::Stale)
    }

    /// Validates that `format` is permitted for outbound copy (client -> workstation).
    pub fn can_copy(&self, format: Format) -> bool {
        match format {
            Format::Text => self.access.write,
            Format::Image => self.access.write && self.clipboard_image_capability,
            Format::Files => self.access.write && self.access.files_write,
        }
    }

    /// Validates that `format` is permitted for inbound paste (workstation -> client).
    pub fn can_paste(&self, format: Format) -> bool {
        match format {
            Format::Text => self.access.read,
            Format::Image => self.access.read && self.clipboard_image_capability,
            Format::Files => self.access.read && self.access.files_read,
        }
    }

    /// Converts an authenticated inbound [`Item`] from `work_clipboard::Clipboard::paste`
    /// into a [`DesktopClipboardPayload`], enforcing live read grants and `clipboard_image`
    /// capability and registering display-only file offers without writing anything to disk.
    pub fn accept_remote_item(
        &mut self,
        expected: Revision,
        item: Item,
    ) -> Result<(Revision, DesktopClipboardPayload), ClipboardError> {
        if expected != self.current_revision() {
            return Err(ClipboardError::Conflict);
        }
        let format = item.format();
        if !self.can_paste(format) {
            return Err(ClipboardError::Denied);
        }
        item.validate()?;
        let payload = match &item {
            Item::Text(text) => {
                // H8: a new text selection replaces any earlier inbound file offers.
                self.pending_offers.clear();
                DesktopClipboardPayload::Text(text.clone())
            }
            Item::Image {
                width,
                height,
                rgba,
            } => {
                // H8: a new image selection replaces any earlier inbound file offers.
                self.pending_offers.clear();
                DesktopClipboardPayload::RgbaImage {
                    width: *width,
                    height: *height,
                    rgba: rgba.clone(),
                }
            }
            Item::Files(entries) => {
                let offers = self.register_file_offers(entries);
                DesktopClipboardPayload::FileOffers(offers)
            }
        };
        let next = self.bump_revision()?;
        let publishable = matches!(
            payload,
            DesktopClipboardPayload::Text(_) | DesktopClipboardPayload::RgbaImage { .. }
        );
        self.pending_os_publish = publishable;
        self.pending_inbound_seq = publishable.then(|| self.next_event_seq());
        if let Some(mut prev) = self.last_received.replace(payload.clone()) {
            prev.wipe();
        }
        Ok((next, payload))
    }

    /// Discards any pending (unwritten) inbound remote clipboard payload when the user
    /// copies newer local content before inbound publication ran, preventing stale inbound
    /// data from overwriting a fresher local copy.
    pub fn discard_pending_inbound(&mut self) {
        self.pending_inbound_seq = None;
        if self.pending_os_publish {
            self.pending_os_publish = false;
            if let Some(mut stale) = self.last_received.take() {
                stale.wipe();
            }
        }
    }

    /// Returns true if an inbound text/image item is staged and awaiting OS publication.
    pub fn has_pending_os_publish(&self) -> bool {
        self.pending_os_publish
    }

    /// Publishes any newly arrived remote UTF-8 text or RGBA8 image payload into the local
    /// OS clipboard (`backend`), strictly gated by live read grants and `clipboard_image`
    /// capability and recording echo-suppression state. Clears staged content immediately on
    /// publication error so failed payloads never linger or retry in a loop.
    pub fn publish_inbound_to_os<B: WorkClipboardBackend + ?Sized>(
        &mut self,
        backend: &mut B,
    ) -> Result<bool, String> {
        if !self.access.read {
            self.discard_pending_inbound();
            return Ok(false);
        }
        if !self.pending_os_publish {
            return Ok(false);
        }
        if self
            .pending_inbound_seq
            .is_some_and(|seq| seq < self.last_local_update_seq)
        {
            self.discard_pending_inbound();
            return Ok(false);
        }
        let Some(payload) = self.last_received.clone() else {
            self.pending_os_publish = false;
            self.pending_inbound_seq = None;
            return Ok(false);
        };
        match &payload {
            DesktopClipboardPayload::Text(text) => {
                if let Err(err) = backend.set_text(text) {
                    self.discard_pending_inbound();
                    return Err(err);
                }
                self.replace_last_synced(Some(LastSyncedSelection::Text(text.clone())));
                self.last_synced_revision = Some(self.current_revision());
                self.pending_os_publish = false;
                self.pending_inbound_seq = None;
                Ok(true)
            }
            DesktopClipboardPayload::RgbaImage {
                width,
                height,
                rgba,
            } => {
                if !self.can_paste(Format::Image) {
                    self.discard_pending_inbound();
                    return Ok(false);
                }
                if let Err(err) = backend.set_image_rgba(*width, *height, rgba) {
                    self.discard_pending_inbound();
                    return Err(err);
                }
                self.replace_last_synced(Some(LastSyncedSelection::Image {
                    hash: content_hash_rgba(*width, *height, rgba),
                    width: *width,
                    height: *height,
                }));
                self.last_synced_revision = Some(self.current_revision());
                self.pending_os_publish = false;
                self.pending_inbound_seq = None;
                Ok(true)
            }
            DesktopClipboardPayload::FileOffers(_) => {
                self.pending_os_publish = false;
                self.pending_inbound_seq = None;
                Ok(false)
            }
        }
    }

    /// Reads local OS clipboard image (up to 32 MiB RGBA8 when `clipboard_image` is active)
    /// or UTF-8 text (up to 1 MiB UTF-16) for outbound sync to the workstation, strictly
    /// gated by `access.write` and suppressing echo loops using one active selection identity.
    pub fn read_outbound_from_os<B: WorkClipboardBackend + ?Sized>(
        &self,
        backend: &B,
    ) -> Result<Option<DesktopClipboardPayload>, String> {
        if !self.access.write {
            return Ok(None);
        }
        if self.can_copy(Format::Image)
            && let Some((width, height, mut rgba)) = backend.get_image_rgba()?
        {
            if validate_rgba_bounds(width, height, rgba.len()).is_err() {
                volatile_zero_bytes_vec_full(&mut rgba);
                return Ok(None);
            }
            let hash = content_hash_rgba(width, height, &rgba);
            if matches!(
                self.last_synced,
                Some(LastSyncedSelection::Image {
                    hash: prev_hash,
                    width: prev_w,
                    height: prev_h,
                }) if prev_hash == hash && prev_w == width && prev_h == height
            ) {
                volatile_zero_bytes_vec_full(&mut rgba);
                return Ok(None);
            }
            return Ok(Some(DesktopClipboardPayload::RgbaImage {
                width,
                height,
                rgba,
            }));
        }
        let Some(mut text) = backend.get_text()?.map(exclude_browser_code) else {
            return Ok(None);
        };
        if text.is_empty() || validate_utf8_text_within_utf16_limit(text.as_bytes()).is_err() {
            wipe_string(&mut text);
            return Ok(None);
        }
        if matches!(&self.last_synced, Some(LastSyncedSelection::Text(prev)) if prev == &text) {
            wipe_string(&mut text);
            return Ok(None);
        }
        Ok(Some(DesktopClipboardPayload::Text(text)))
    }

    /// Records `text` as the single active synchronized outbound clipboard selection at the
    /// current revision so subsequent OS polls do not re-send the same content.
    pub fn note_outbound_synced(&mut self, text: &str) {
        self.replace_last_synced(Some(LastSyncedSelection::Text(text.to_owned())));
        self.last_synced_revision = Some(self.current_revision());
    }

    /// Records an RGBA8 image as the single active synchronized outbound selection at
    /// the current revision so subsequent OS polls do not echo it back.
    pub fn note_outbound_image_synced(&mut self, width: u32, height: u32, rgba: &[u8]) {
        self.replace_last_synced(Some(LastSyncedSelection::Image {
            hash: content_hash_rgba(width, height, rgba),
            width,
            height,
        }));
        self.last_synced_revision = Some(self.current_revision());
    }

    /// Records any outbound [`DesktopClipboardPayload`] for echo suppression.
    pub fn note_outbound_payload_synced(&mut self, payload: &DesktopClipboardPayload) {
        match payload {
            DesktopClipboardPayload::Text(text) => self.note_outbound_synced(text),
            DesktopClipboardPayload::RgbaImage {
                width,
                height,
                rgba,
            } => self.note_outbound_image_synced(*width, *height, rgba),
            DesktopClipboardPayload::FileOffers(_) => {}
        }
    }

    fn replace_last_synced(&mut self, next: Option<LastSyncedSelection>) {
        if let Some(mut old) = self.last_synced.take() {
            old.wipe();
        }
        self.last_synced = next;
    }

    fn register_file_offers(&mut self, entries: &[FileEntry]) -> Vec<PendingFileOffer> {
        self.pending_offers.clear();
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let offer_id = self.next_offer_id;
            self.next_offer_id = self.next_offer_id.saturating_add(1);
            let offer = PendingFileOffer {
                offer_id,
                share: entry.share,
                source: entry.source,
                version: entry.version,
                size: entry.size,
                sha256: entry.sha256,
                name: entry.name.clone(),
                accepted: false,
                state: FileOfferState::Pending,
            };
            self.pending_offers.insert(offer_id, offer.clone());
            out.push(offer);
        }
        out
    }

    /// Builds an outbound [`Item`] from local desktop text, RGBA8 image bytes, or file offers,
    /// enforcing live write grants, `clipboard_image` capability, and wire item validation.
    pub fn prepare_outbound_item(
        &self,
        payload: DesktopClipboardPayload,
    ) -> Result<Item, ClipboardError> {
        let format = payload.format();
        if !self.can_copy(format) {
            return Err(ClipboardError::Denied);
        }
        let item = payload.into_item();
        item.validate()?;
        Ok(item)
    }

    /// Lists all pending workstation file offers awaiting explicit user consent.
    pub fn pending_file_offers(&self) -> Vec<PendingFileOffer> {
        self.pending_offers.values().cloned().collect()
    }

    /// Peeks a pending file offer without mutating its accepted flag (so callers only
    /// mark it accepted once transfer negotiation/queueing actually succeeds).
    pub fn peek_file_offer(&self, offer_id: u64) -> Option<PendingFileOffer> {
        self.pending_offers.get(&offer_id).cloned()
    }

    /// Finds an existing pending file offer matching exact wire identity
    /// `(share, source, version, size, sha256)` (H4).
    pub fn find_matching_file_offer(
        &self,
        share: u64,
        source: u64,
        version: u64,
        size: u64,
        sha256: &[u8; 32],
    ) -> Option<PendingFileOffer> {
        self.pending_offers
            .values()
            .find(|o| {
                o.share == share
                    && o.source == source
                    && o.version == version
                    && o.size == size
                    && &o.sha256 == sha256
            })
            .cloned()
    }

    /// Restores a previously consented queued inbound clipboard file offer onto a fresh
    /// adapter after an automatic `PendingFileTransportReset` (`Disconnect` -> `Resume`) (H4).
    /// Re-binds to an existing matching `(share, source, version, size, sha256)` entry if
    /// already present; otherwise inserts preserving its stable `offer_id` when free.
    pub fn restore_consented_file_offer(&mut self, mut offer: PendingFileOffer) -> u64 {
        if let Some(existing) = self.find_matching_file_offer(
            offer.share,
            offer.source,
            offer.version,
            offer.size,
            &offer.sha256,
        ) {
            return existing.offer_id;
        }
        let assigned_id =
            if offer.offer_id != 0 && !self.pending_offers.contains_key(&offer.offer_id) {
                offer.offer_id
            } else {
                let id = self.next_offer_id.max(1);
                self.next_offer_id = id.saturating_add(1);
                id
            };
        if self.next_offer_id <= assigned_id {
            self.next_offer_id = assigned_id.saturating_add(1);
        }
        offer.offer_id = assigned_id;
        offer.accepted = false;
        offer.state = FileOfferState::Pending;
        self.pending_offers.insert(assigned_id, offer);
        assigned_id
    }

    /// Sets the explicit negotiation lifecycle state of a pending file offer (H8).
    pub fn set_file_offer_state(
        &mut self,
        offer_id: u64,
        state: FileOfferState,
    ) -> Option<PendingFileOffer> {
        let offer = self.pending_offers.get_mut(&offer_id)?;
        offer.accepted = matches!(state, FileOfferState::Accepted);
        offer.state = state;
        Some(offer.clone())
    }

    /// Sets the `accepted` state of a pending file offer.
    pub fn set_file_offer_accepted(
        &mut self,
        offer_id: u64,
        accepted: bool,
    ) -> Option<PendingFileOffer> {
        let state = if accepted {
            FileOfferState::Accepted
        } else {
            FileOfferState::Pending
        };
        self.set_file_offer_state(offer_id, state)
    }

    /// Marks a pending file offer as accepted by the user and returns its metadata for transfer.
    pub fn accept_file_offer(&mut self, offer_id: u64) -> Option<PendingFileOffer> {
        self.set_file_offer_accepted(offer_id, true)
    }

    /// Declines and removes a pending file offer.
    pub fn decline_file_offer(&mut self, offer_id: u64) -> bool {
        self.pending_offers.remove(&offer_id).is_some()
    }

    /// Returns the last received remote payload, if not cleared.
    pub fn last_received(&self) -> Option<&DesktopClipboardPayload> {
        self.last_received.as_ref()
    }

    fn clear_staged(&mut self) {
        self.pending_offers.clear();
        self.pending_os_publish = false;
        self.pending_inbound_seq = None;
        self.last_synced_revision = None;
        self.replace_last_synced(None);
        if let Some(mut payload) = self.last_received.take() {
            payload.wipe();
        }
    }

    /// Immediately revokes clipboard grants and wipes all staged payloads and pending offers
    /// (called on focus loss, ReleaseInput, disconnect, handoff, or revocation).
    pub fn teardown(&mut self) {
        self.access = Access::default();
        self.clear_staged();
    }

    /// Immediately revokes clipboard grants, wipes all staged state, and resets `backend`.
    pub fn teardown_with_backend<B: WorkClipboardBackend + ?Sized>(&mut self, backend: &mut B) {
        self.teardown();
        backend.clear_session_state();
    }
}

impl Drop for WorkClipboardAdapter {
    fn drop(&mut self) {
        self.clear_staged();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeClipboardBackend {
        os_text: Option<String>,
        os_image: Option<(u32, u32, Vec<u8>)>,
        owned_by_workstation: bool,
        fail_writes: bool,
        get_calls: std::cell::Cell<u64>,
        get_image_calls: std::cell::Cell<u64>,
        set_calls: u64,
        set_image_calls: u64,
        clear_calls: u64,
    }

    impl FakeClipboardBackend {
        fn set_external_text(&mut self, text: impl Into<String>) {
            self.os_text = Some(text.into());
            self.os_image = None;
            self.owned_by_workstation = false;
        }
    }

    impl WorkClipboardBackend for FakeClipboardBackend {
        fn get_text(&self) -> Result<Option<String>, String> {
            self.get_calls.set(self.get_calls.get() + 1);
            Ok(self.os_text.clone())
        }

        fn set_text(&mut self, text: &str) -> Result<(), String> {
            if self.fail_writes {
                return Err("injected OS clipboard write failure".into());
            }
            self.set_calls += 1;
            self.os_text = Some(text.to_owned());
            self.os_image = None;
            self.owned_by_workstation = true;
            Ok(())
        }

        fn get_image_rgba(&self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
            self.get_image_calls.set(self.get_image_calls.get() + 1);
            Ok(self.os_image.clone())
        }

        fn set_image_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
            if self.fail_writes {
                return Err("injected OS clipboard image write failure".into());
            }
            validate_rgba_bounds(width, height, rgba.len())?;
            self.set_image_calls += 1;
            self.os_image = Some((width, height, rgba.to_vec()));
            self.os_text = None;
            self.owned_by_workstation = true;
            Ok(())
        }

        fn note_external_clipboard_update(&mut self) {
            self.owned_by_workstation = false;
        }

        fn owns_current_os_clipboard(&self) -> bool {
            self.owned_by_workstation
        }

        fn clear_session_state(&mut self) {
            self.clear_calls += 1;
            if !self.owned_by_workstation {
                return;
            }
            self.owned_by_workstation = false;
            if let Some((_, _, mut rgba)) = self.os_image.take() {
                volatile_zero_bytes(&mut rgba);
            }
            if let Some(mut text) = self.os_text.take() {
                wipe_string(&mut text);
            }
        }
    }

    #[test]
    fn browser_code_is_local_even_across_echoes_and_rebinding() {
        let mut adapter = WorkClipboardAdapter::new();
        let mut backend = FakeClipboardBackend::default();
        let access = Access {
            read: true,
            write: true,
            files_read: false,
            files_write: false,
        };
        adapter.set_access(access);
        adapter
            .accept_remote_item(adapter.current_revision(), Item::Text("old".into()))
            .unwrap();
        adapter.copy_browser_code(&mut backend, "one-use").unwrap();
        assert!(!adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(backend.os_text.as_deref(), Some("one-use"));
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        adapter.teardown();
        let mut adapter = WorkClipboardAdapter::new();
        adapter.set_access(access);
        adapter
            .copy_browser_code(&mut backend, "newer-invite")
            .unwrap();
        backend.set_external_text("one-use");
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        backend.set_external_text("regular copy");
        assert_eq!(
            adapter.read_outbound_from_os(&backend).unwrap(),
            Some(DesktopClipboardPayload::Text("regular copy".into()))
        );
    }

    #[test]
    fn os_clipboard_gating_loop_suppression_and_revocation_teardown() {
        let mut adapter = WorkClipboardAdapter::new();
        let mut backend = FakeClipboardBackend {
            os_text: Some("private-local-secret".into()),
            ..Default::default()
        };

        // Write denied: outbound read must NOT even query the OS clipboard.
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        assert_eq!(backend.get_calls.get(), 0);
        assert_eq!(backend.get_image_calls.get(), 0);

        // Grant read+write and accept a remote item -> publishes to OS once.
        adapter.set_access(Access {
            read: true,
            write: true,
            files_read: false,
            files_write: false,
        });
        let rev1 = adapter.current_revision();
        let (rev2, _) = adapter
            .accept_remote_item(rev1, Item::Text("from-workstation".into()))
            .unwrap();
        assert!(adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(backend.os_text.as_deref(), Some("from-workstation"));
        assert_eq!(backend.set_calls, 1);
        assert_eq!(adapter.last_synced_revision(), Some(rev2));

        // Second publish is a no-op; polling OS clipboard suppresses echo loop!
        assert!(!adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        assert_eq!(backend.get_calls.get(), 1);

        // User copies new text locally -> outbound read yields it once, then loop-suppresses.
        backend.os_text = Some("copied-on-client".into());
        assert_eq!(
            adapter.read_outbound_from_os(&backend).unwrap(),
            Some(DesktopClipboardPayload::Text("copied-on-client".into()))
        );
        adapter.note_outbound_synced("copied-on-client");
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);

        // Revoking read blocks inbound publish even if a remote item was accepted earlier.
        let rev3 = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(rev3, Item::Text("should-not-publish".into()))
            .unwrap();
        adapter.set_access(Access {
            read: false,
            write: true,
            files_read: false,
            files_write: false,
        });
        assert!(!adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(backend.set_calls, 1);

        // Teardown revokes everything, wipes staged state, and notifies backend.
        adapter.teardown_with_backend(&mut backend);
        assert_eq!(adapter.access(), Access::default());
        assert!(adapter.last_received().is_none());
        assert!(adapter.last_synced_revision().is_none());
        assert_eq!(backend.clear_calls, 1);
        let calls_before = backend.get_calls.get();
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        assert_eq!(backend.get_calls.get(), calls_before);
    }

    #[test]
    fn large_text_up_to_one_mib_utf16_is_accepted_and_over_cap_rejected() {
        let mut adapter = WorkClipboardAdapter::new();
        adapter.set_access(Access {
            read: true,
            write: true,
            files_read: false,
            files_write: false,
        });

        // 256 KiB UTF-8 ASCII = 512 KiB UTF-16 + 2 bytes NUL (well above 8 KiB, under 1 MiB).
        let big_text = "A".repeat(256 * 1024);
        let mut backend = FakeClipboardBackend {
            os_text: Some(big_text.clone()),
            ..Default::default()
        };
        let outbound = adapter
            .read_outbound_from_os(&backend)
            .unwrap()
            .expect("256 KiB text must pass without artificial 8 KiB cap");
        assert_eq!(outbound, DesktopClipboardPayload::Text(big_text.clone()));
        let item = adapter.prepare_outbound_item(outbound).unwrap();
        assert_eq!(item, Item::Text(big_text));

        // Maximum exact UTF-16 boundary: (MAX_TEXT_UTF16_BYTES / 2 - 1) BMP chars = 524_287 chars.
        let max_text = "B".repeat(MAX_TEXT_UTF16_BYTES / 2 - 1);
        let rev = adapter.current_revision();
        let (_, payload) = adapter
            .accept_remote_item(rev, Item::Text(max_text.clone()))
            .unwrap();
        assert_eq!(payload, DesktopClipboardPayload::Text(max_text));
        assert!(adapter.publish_inbound_to_os(&mut backend).unwrap());

        // One char past 1 MiB UTF-16 is rejected cleanly.
        let too_big = "C".repeat(MAX_TEXT_UTF16_BYTES / 2);
        backend.os_text = Some(too_big.clone());
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        assert!(matches!(
            adapter.prepare_outbound_item(DesktopClipboardPayload::Text(too_big)),
            Err(ClipboardError::Invalid)
        ));
    }

    #[test]
    fn rgba_images_enforce_capability_gating_echo_suppression_codec_and_bounds() {
        let mut adapter = WorkClipboardAdapter::new();
        let mut backend = FakeClipboardBackend::default();
        adapter.set_access(Access {
            read: true,
            write: true,
            files_read: false,
            files_write: false,
        });

        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 10, 20, 30, 255,
        ];
        // Capability defaults to false: inbound and outbound images are strictly denied.
        let rev = adapter.current_revision();
        assert_eq!(
            adapter.accept_remote_item(
                rev,
                Item::Image {
                    width: 2,
                    height: 2,
                    rgba: rgba.clone(),
                }
            ),
            Err(ClipboardError::Denied)
        );
        backend.os_image = Some((2, 2, rgba.clone()));
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);
        assert_eq!(backend.get_image_calls.get(), 0);

        // Enable host clipboard_image capability: inbound RGBA publishes to OS and suppresses echo.
        adapter.set_clipboard_image_capability(true);
        let (rev2, payload) = adapter
            .accept_remote_item(
                rev,
                Item::Image {
                    width: 2,
                    height: 2,
                    rgba: rgba.clone(),
                },
            )
            .unwrap();
        assert_eq!(
            payload,
            DesktopClipboardPayload::RgbaImage {
                width: 2,
                height: 2,
                rgba: rgba.clone(),
            }
        );
        assert!(adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(backend.set_image_calls, 1);
        assert_eq!(adapter.last_synced_revision(), Some(rev2));
        // Echo suppression: polling OS returns None for the exact pixels we published.
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);

        // User copies a new local image -> read_outbound_from_os yields it once, then suppresses.
        let mut local_rgba = rgba.clone();
        local_rgba[0] = 42;
        backend.os_image = Some((2, 2, local_rgba.clone()));
        let outbound = adapter
            .read_outbound_from_os(&backend)
            .unwrap()
            .expect("new local image should be read");
        assert_eq!(
            outbound,
            DesktopClipboardPayload::RgbaImage {
                width: 2,
                height: 2,
                rgba: local_rgba.clone(),
            }
        );
        adapter.note_outbound_payload_synced(&outbound);
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);

        // Both PNG (Unix/macOS) and BITMAPV5HEADER BMP (Windows) roundtrip pixel-exact with alpha.
        let png = encode_rgba_for_os_clipboard(2, 2, &rgba, false).unwrap();
        assert_eq!(
            decode_os_clipboard_image(&png, true).unwrap(),
            (2, 2, rgba.clone())
        );
        let bmp = encode_rgba_for_os_clipboard(2, 2, &rgba, true).unwrap();
        assert_eq!(
            decode_os_clipboard_image(&bmp, false).unwrap(),
            (2, 2, rgba.clone())
        );

        // Over-limit dimensions and > 32 MiB pixel buffers are rejected before allocation.
        assert!(validate_rgba_bounds(MAX_IMAGE_SIDE + 1, 1, 4).is_err());
        assert!(validate_rgba_bounds(4096, 4096, 4096 * 4096 * 4).is_err()); // 64 MiB > 32 MiB
        assert!(validate_rgba_bounds(2048, 4096, MAX_IMAGE_RGBA_BYTES).is_ok()); // exact 32 MiB

        // Revoking clipboard_image capability wipes any staged inbound image immediately.
        adapter.set_clipboard_image_capability(false);
        assert!(adapter.last_received().is_none());
    }

    #[test]
    fn enforces_grants_revision_and_teardown_wipe() {
        let mut adapter = WorkClipboardAdapter::new();
        let rev = adapter.current_revision();

        // Deny-all by default.
        assert_eq!(
            adapter.accept_remote_item(rev, Item::Text("hello".into())),
            Err(ClipboardError::Denied)
        );

        adapter.set_access(Access {
            read: true,
            write: false,
            files_read: true,
            files_write: false,
        });

        let (rev2, payload) = adapter
            .accept_remote_item(rev, Item::Text("hello".into()))
            .unwrap();
        assert_eq!(payload, DesktopClipboardPayload::Text("hello".into()));
        assert!(rev2 > rev);

        // Debug redacts clipboard text.
        let dbg = format!("{payload:?}");
        assert!(!dbg.contains("hello"));

        // Stale revision conflicts.
        assert_eq!(
            adapter.accept_remote_item(rev, Item::Text("again".into())),
            Err(ClipboardError::Conflict)
        );

        // Outbound copy denied when write == false.
        assert!(matches!(
            adapter.prepare_outbound_item(DesktopClipboardPayload::Text("out".into())),
            Err(ClipboardError::Denied)
        ));

        // File offer requires explicit accept and carries no path.
        let entry = FileEntry {
            share: 1,
            source: 2,
            version: 3,
            size: 1024,
            sha256: [9u8; 32],
            name: "report.pdf".into(),
        };
        let (_, payload) = adapter
            .accept_remote_item(rev2, Item::Files(vec![entry]))
            .unwrap();
        let DesktopClipboardPayload::FileOffers(ref offers) = payload else {
            panic!("expected file offers");
        };
        assert_eq!(offers.len(), 1);
        assert!(!offers[0].accepted);
        let offer_dbg = format!("{:?}", offers[0]);
        assert!(!offer_dbg.contains("report.pdf"));
        let accepted = adapter.accept_file_offer(offers[0].offer_id).unwrap();
        assert!(accepted.accepted);
        assert_eq!(accepted.name, "report.pdf");

        // Teardown wipes staged items, offers, and access.
        adapter.teardown();
        assert_eq!(adapter.access(), Access::default());
        assert!(adapter.pending_file_offers().is_empty());
        assert!(adapter.last_received().is_none());
    }

    #[test]
    fn text_image_same_text_is_not_false_echo_suppressed_and_offers_invalidate() {
        let mut adapter = WorkClipboardAdapter::new();
        let mut backend = FakeClipboardBackend::default();
        adapter.set_access(Access {
            read: true,
            write: true,
            files_read: true,
            files_write: true,
        });
        adapter.set_clipboard_image_capability(true);

        // 1. Sync text "alpha".
        backend.set_external_text("alpha");
        let first = adapter.read_outbound_from_os(&backend).unwrap().unwrap();
        assert_eq!(first, DesktopClipboardPayload::Text("alpha".into()));
        adapter.note_outbound_payload_synced(&first);
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);

        // 2. Sync image -> replaces single LastSyncedSelection identity.
        let rgba = vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 1, 2, 3, 255,
        ];
        let rev = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(
                rev,
                Item::Image {
                    width: 2,
                    height: 2,
                    rgba: rgba.clone(),
                },
            )
            .unwrap();
        assert!(adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(adapter.read_outbound_from_os(&backend).unwrap(), None);

        // 3. User copies "alpha" again locally -> MUST NOT be suppressed by old text echo!
        backend.set_external_text("alpha");
        let again = adapter
            .read_outbound_from_os(&backend)
            .unwrap()
            .expect("re-copying earlier text after image must NOT be suppressed");
        assert_eq!(again, DesktopClipboardPayload::Text("alpha".into()));

        // 4. Inbound file offers are invalidated when a newer text or image arrives (H8).
        let entry = FileEntry {
            share: 1,
            source: 2,
            version: 1,
            size: 16,
            sha256: [7u8; 32],
            name: "old.txt".into(),
        };
        let rev = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(rev, Item::Files(vec![entry]))
            .unwrap();
        assert_eq!(adapter.pending_file_offers().len(), 1);
        let rev = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(rev, Item::Text("replacement".into()))
            .unwrap();
        assert!(
            adapter.pending_file_offers().is_empty(),
            "new text selection must invalidate superseded file offers"
        );
    }

    #[test]
    fn os_ownership_preserved_for_external_app_and_publish_error_clears_staged() {
        let mut adapter = WorkClipboardAdapter::new();
        let mut backend = FakeClipboardBackend::default();
        adapter.set_access(Access {
            read: true,
            write: true,
            files_read: false,
            files_write: false,
        });

        // Publish workstation text, then another app replaces the OS clipboard.
        let rev = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(rev, Item::Text("work-secret".into()))
            .unwrap();
        assert!(adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert!(backend.owns_current_os_clipboard());

        backend.set_external_text("another-app-clipboard");
        assert!(!backend.owns_current_os_clipboard());
        adapter.teardown_with_backend(&mut backend);
        assert_eq!(
            backend.os_text.as_deref(),
            Some("another-app-clipboard"),
            "teardown must NEVER wipe a newer unrelated local clipboard owned by another app"
        );

        // Failed OS publish immediately clears staged payload instead of retaining/retrying it.
        adapter.set_access(Access {
            read: true,
            write: false,
            files_read: false,
            files_write: false,
        });
        backend.fail_writes = true;
        let rev = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(rev, Item::Text("sensitive-pending".into()))
            .unwrap();
        assert!(adapter.publish_inbound_to_os(&mut backend).is_err());
        assert!(!adapter.has_pending_os_publish());
        assert!(adapter.last_received().is_none());
    }

    #[test]
    fn decoder_enforces_malformed_bounds_explicit_bmp_transparency_and_utf16_boundary() {
        // Malformed PNG and BMP rejected cleanly.
        assert!(decode_os_clipboard_image(b"\x89PNG\r\n\x1a\nnot-a-real-png", true).is_err());
        assert!(decode_os_clipboard_image(b"BM\x00\x00\x00\x00truncated", false).is_err());

        // Crafted BMP with u32::MAX header size must not panic/overflow on checked arithmetic.
        let mut overflow_bmp = vec![0u8; 128];
        overflow_bmp[0..2].copy_from_slice(b"BM");
        overflow_bmp[10..14].copy_from_slice(&122u32.to_le_bytes());
        overflow_bmp[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
        overflow_bmp[30..34].copy_from_slice(&BMP_BI_BITFIELDS.to_le_bytes());
        assert!(decode_os_clipboard_image(&overflow_bmp, false).is_err());

        // BMP V5 with explicit alpha mask (0xff00_0000) preserves intentionally transparent pixels!
        let transparent_rgba = vec![0u8, 0, 0, 0, 10, 20, 30, 0, 40, 50, 60, 0, 70, 80, 90, 0];
        let v5_bmp = encode_rgba_for_os_clipboard(2, 2, &transparent_rgba, true).unwrap();
        let (w, h, decoded) = decode_os_clipboard_image(&v5_bmp, false).unwrap();
        assert_eq!((w, h), (2, 2));
        assert!(
            decoded.as_chunks::<4>().0.iter().all(|px| px[3] == 0),
            "explicit V5 alpha mask must preserve all-transparent pixels instead of forcing 255"
        );

        // Oversized metadata PNG header (> MAX_IMAGE_SIDE) rejected before pixel decode.
        let mut fake_png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        fake_png.extend_from_slice(&13u32.to_be_bytes());
        fake_png.extend_from_slice(b"IHDR");
        fake_png.extend_from_slice(&(MAX_IMAGE_SIDE + 1).to_be_bytes());
        fake_png.extend_from_slice(&1u32.to_be_bytes());
        fake_png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert!(decode_os_clipboard_image(&fake_png, true).is_err());

        // Exact UTF-16 boundary helper enforces 1 MiB cap pre-clone (including surrogate pairs).
        let exact_ascii = "x".repeat(MAX_TEXT_UTF16_BYTES / 2 - 1);
        assert!(validate_utf8_text_within_utf16_limit(exact_ascii.as_bytes()).is_ok());
        let over_ascii = "x".repeat(MAX_TEXT_UTF16_BYTES / 2);
        assert!(validate_utf8_text_within_utf16_limit(over_ascii.as_bytes()).is_err());
        // 4-byte emoji takes 2 UTF-16 code units = 4 UTF-16 bytes.
        let emoji_count = (MAX_TEXT_UTF16_BYTES - 2) / 4;
        let exact_emoji = "😀".repeat(emoji_count);
        assert!(validate_utf8_text_within_utf16_limit(exact_emoji.as_bytes()).is_ok());
        let over_emoji = "😀".repeat(emoji_count + 1);
        assert!(validate_utf8_text_within_utf16_limit(over_emoji.as_bytes()).is_err());
        assert!(validate_utf8_text_within_utf16_limit(b"has\0nul").is_err());
    }

    #[test]
    fn m4_zeroizable_nul_buffer_and_full_capacity_zeroization() {
        // Interior NUL is rejected without panic.
        assert!(build_zeroizable_nul_buffer("bad\0text").is_err());

        // Valid secret text builds a NUL-terminated Vec<u8>, and volatile_zero_bytes_vec_full
        // zeroes the ENTIRE backing capacity (including spare capacity past `len()`).
        let mut buf = build_zeroizable_nul_buffer("top-secret-password-12345").unwrap();
        assert_eq!(buf.last(), Some(&0u8));
        buf.reserve(64);
        let cap = buf.capacity();
        volatile_zero_bytes_vec_full(&mut buf);
        assert!(buf.is_empty());
        // SAFETY: `volatile_zero_bytes_vec_full` wrote `0u8` across `0..cap` of live allocation.
        let backing = unsafe { std::slice::from_raw_parts(buf.as_ptr(), cap) };
        assert!(
            backing.iter().all(|&b| b == 0),
            "clipboard outgoing NUL buffer spare capacity must be completely zeroed"
        );
    }

    #[test]
    fn h5_receive_only_local_copy_discards_older_staged_inbound_clipboard_item() {
        let mut adapter = WorkClipboardAdapter::new();
        let mut backend = FakeClipboardBackend::default();
        adapter.set_access(Access {
            read: true,
            write: false,
            files_read: false,
            files_write: false,
        });

        // Remote item arrives first, then user performs a newer local copy in receive-only mode.
        let rev = adapter.current_revision();
        let _ = adapter
            .accept_remote_item(rev, Item::Text("stale-remote-copy".into()))
            .unwrap();
        assert!(adapter.has_pending_os_publish());

        backend.os_text = Some("newer-local-copy".into());
        backend.note_external_clipboard_update();
        adapter.note_local_clipboard_change();

        // Older staged inbound remote item was discarded so publish does NOT clobber local copy!
        assert!(!adapter.has_pending_os_publish());
        assert!(!adapter.publish_inbound_to_os(&mut backend).unwrap());
        assert_eq!(backend.os_text.as_deref(), Some("newer-local-copy"));
    }
}
