//! Multi-window surface registry driven by `nightjar_policy::workstation::windows::WindowController`.
//!
//! Reconciles host [`SurfaceSnapshot`]s (`Monitor`, `Application`, `Dialog`) into
//! per-surface native window descriptors and SDL3 window handles:
//! - Each remote `Application` gets its own top-level native window.
//! - Each remote `Dialog` is parented to its parent surface's native window (and
//!   marked modal when `surface.modal` is true).
//! - Switching between `PresentationMode::Desktop`, `PresentationMode::AppWindows`,
//!   and `PresentationMode::SingleMonitor { display_id }` updates surface visibility
//!   without ending or detaching the active `WorkSession`.
//! - Resize, minimize, close, and focus events forward through [`WindowController`]
//!   with DPI/letterbox coordinate mapping.
//! - Leaves the single-window GameStream path in `main.rs` 100% untouched.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;

use nightjar_core::video::{COLORSPACE_REC_601, COLORSPACE_REC_2020};
use nightjar_desktop_media::workstation::video::{DecodedWorkFrame, DecodedWorkPixels};
use nightjar_desktop_ui::ui::work::PresentationMode;
#[cfg(test)]
use nightjar_policy::workstation::windows::{SurfaceFrame, WindowAction};
use nightjar_policy::workstation::{
    InputId,
    windows::{
        Error as WindowError, FocusChange, PointerAction, Rect, ReleaseReport, Surface, SurfaceKey,
        SurfaceKind, SurfacePoint, SurfaceSnapshot, ViewLayout, ViewSize, WindowController,
    },
};
use sdl3_sys::everything::*;

/// Opaque handle to a native OS window managed by [`NativeWindowBackend`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeWindowId(pub u64);

/// Platform-independent descriptor of one managed remote workstation surface window.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceWindowDescriptor {
    pub key: SurfaceKey,
    pub kind: SurfaceKind,
    pub parent: Option<SurfaceKey>,
    pub modal: bool,
    pub bounds: Rect,
    pub scale_pct: u16,
    pub view_size: ViewSize,
    pub layout: Option<ViewLayout>,
    pub visible: bool,
    pub minimized: bool,
    pub focused: bool,
    pub presented_revision: Option<u64>,
    pub frame_cleared: bool,
    pub title: String,
}

/// Platform window backend abstraction so SDL3 drives real native windows on
/// desktop while unit tests exercise every multi-window invariant headlessly.
pub trait NativeWindowBackend {
    fn create_window(
        &mut self,
        desc: &SurfaceWindowDescriptor,
        parent: Option<NativeWindowId>,
    ) -> Result<NativeWindowId, String>;
    fn update_window(&mut self, handle: NativeWindowId, desc: &SurfaceWindowDescriptor);
    fn set_parent(&mut self, handle: NativeWindowId, parent: Option<NativeWindowId>);
    fn set_visible(&mut self, handle: NativeWindowId, visible: bool);
    fn focus_window(&mut self, handle: NativeWindowId);
    fn set_title(&mut self, _handle: NativeWindowId, _title: &str) {}
    fn present_window_frame(
        &mut self,
        _handle: NativeWindowId,
        _frame: &DecodedWorkFrame,
        _view_size: ViewSize,
        _layout: Option<ViewLayout>,
    ) -> bool {
        true
    }
    /// Uploads decoded pixels to the window texture without clearing or presenting,
    /// so an overlay pass can composite video and toolbar in a single `SDL_RenderPresent`.
    fn upload_window_frame(
        &mut self,
        handle: NativeWindowId,
        frame: &DecodedWorkFrame,
        view_size: ViewSize,
        layout: Option<ViewLayout>,
    ) -> bool {
        self.present_window_frame(handle, frame, view_size, layout)
    }
    fn clear_window_frame(&mut self, handle: NativeWindowId);
    fn destroy_window(&mut self, handle: NativeWindowId);
}

struct SdlWindowTexture {
    raw: *mut SDL_Texture,
    width: u32,
    height: u32,
    pixel_format: SDL_PixelFormat,
    colorspace: SDL_Colorspace,
}

struct SdlManagedWindow {
    window: *mut SDL_Window,
    renderer: *mut SDL_Renderer,
    texture: Option<SdlWindowTexture>,
    last_dst: Option<SDL_FRect>,
    parent: Option<NativeWindowId>,
    last_remote_bounds: Rect,
    /// Previous SDL logical window size `(w, h)` applied for `last_remote_bounds`,
    /// used to distinguish ordinary remote resizes from genuine local user resizes.
    last_remote_logical: (i32, i32),
    last_modal: bool,
    last_minimized: bool,
}

/// Converts remote physical pixel bounds to SDL logical window points using pixel density.
fn logical_window_size(bounds: Rect, density: f32) -> (i32, i32) {
    let scale = if density.is_finite() && density > 0.0 {
        1.0 / density
    } else {
        1.0
    };
    let w = (bounds.width as f32 * scale).round().clamp(160.0, 16_384.0) as i32;
    let h = (bounds.height as f32 * scale)
        .round()
        .clamp(120.0, 16_384.0) as i32;
    (w, h)
}

/// Decides whether `update_window` should resize the native SDL window:
/// decoupled from `modal`/`scale_pct`/`minimized` changes and skipped when the user
/// resized locally (comparing the current viewport and window size against the **previous**
/// remote logical dimensions, never against the newly arriving remote bounds).
fn should_resize_on_update(
    prev_bounds: Rect,
    prev_remote_logical: (i32, i32),
    desc: &SurfaceWindowDescriptor,
    cur_logical_size: Option<(i32, i32)>,
) -> bool {
    if desc.bounds == prev_bounds {
        return false;
    }
    let view_matches_prev = (desc.view_size.width as i32 == prev_remote_logical.0
        && desc.view_size.height as i32 == prev_remote_logical.1)
        || (desc.view_size.width == prev_bounds.width
            && desc.view_size.height == prev_bounds.height);
    if !view_matches_prev {
        return false;
    }
    if let Some((cur_w, cur_h)) = cur_logical_size
        && (cur_w != prev_remote_logical.0 || cur_h != prev_remote_logical.1)
    {
        return false;
    }
    true
}

/// Real SDL3 multi-window backend creating separate top-level `SDL_Window`s +
/// dedicated `SDL_Renderer`s for remote workstation apps and parented/modal
/// windows for remote dialogs.
pub struct SdlWindowBackend {
    next_handle: u64,
    windows: BTreeMap<NativeWindowId, SdlManagedWindow>,
    sdl_id_to_handle: BTreeMap<u32, NativeWindowId>,
}

impl Default for SdlWindowBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SdlWindowBackend {
    pub fn new() -> Self {
        Self {
            next_handle: 1,
            windows: BTreeMap::new(),
            sdl_id_to_handle: BTreeMap::new(),
        }
    }

    /// Resolves an incoming SDL3 `windowID` to its [`NativeWindowId`], if managed
    /// by the Work multi-window manager (never matches the launcher/GameStream window).
    pub fn handle_for_sdl_window_id(&self, sdl_window_id: u32) -> Option<NativeWindowId> {
        self.sdl_id_to_handle.get(&sdl_window_id).copied()
    }

    /// Returns the raw `SDL_Window` pointer for a managed handle, if still live.
    pub fn raw_window(&self, handle: NativeWindowId) -> Option<*mut SDL_Window> {
        self.windows.get(&handle).map(|m| m.window)
    }

    /// Re-blits the last presented video texture for `handle` (or opaque black),
    /// invokes `draw_overlay(window, renderer)` to composite a zero-blur compact
    /// `WorkToolbar` / dialog directly onto the window's renderer, and presents.
    pub fn render_overlay_pass(
        &mut self,
        handle: NativeWindowId,
        draw_overlay: impl FnOnce(*mut SDL_Window, *mut SDL_Renderer),
    ) -> bool {
        let Some(managed) = self.windows.get(&handle) else {
            return false;
        };
        if managed.renderer.is_null() {
            return false;
        }
        // SAFETY: `managed.window` and `managed.renderer` are live main-thread SDL3 handles.
        unsafe {
            let _ = SDL_SetRenderDrawColor(managed.renderer, 0, 0, 0, 255);
            let _ = SDL_RenderClear(managed.renderer);
            if let Some(tex) = managed.texture.as_ref() {
                let dst_ptr = managed
                    .last_dst
                    .as_ref()
                    .map_or(std::ptr::null(), |r| r as *const SDL_FRect);
                let _ = SDL_RenderTexture(managed.renderer, tex.raw, std::ptr::null(), dst_ptr);
            }
            draw_overlay(managed.window, managed.renderer);
            SDL_RenderPresent(managed.renderer)
        }
    }

    pub fn open_count(&self) -> usize {
        self.windows.len()
    }

    /// Whether at least one SDL window ID is managed by Work (matches `open_count() > 0` in
    /// production and also recognizes headless test window-ID bindings).
    pub fn has_managed_sdl_windows(&self) -> bool {
        !self.windows.is_empty() || !self.sdl_id_to_handle.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn register_headless_sdl_window_id_for_test(
        &mut self,
        sdl_id: u32,
        handle: NativeWindowId,
    ) {
        self.sdl_id_to_handle.insert(sdl_id, handle);
    }
}

fn sdl_colorspace_for_yuv(colorspace: u8, full_range: bool) -> SDL_Colorspace {
    match (colorspace, full_range) {
        (COLORSPACE_REC_601, true) => SDL_COLORSPACE_BT601_FULL,
        (COLORSPACE_REC_601, false) => SDL_COLORSPACE_BT601_LIMITED,
        (COLORSPACE_REC_2020, true) => SDL_COLORSPACE_BT2020_FULL,
        (COLORSPACE_REC_2020, false) => SDL_COLORSPACE_BT2020_LIMITED,
        (_, true) => SDL_COLORSPACE_BT709_FULL,
        (_, false) => SDL_COLORSPACE_BT709_LIMITED,
    }
}

fn create_sdl_surface_texture(
    renderer: *mut SDL_Renderer,
    width: u32,
    height: u32,
    pixel_format: SDL_PixelFormat,
    colorspace: SDL_Colorspace,
) -> *mut SDL_Texture {
    // SAFETY: `renderer` is a live SDL3 renderer owned by `SdlWindowBackend`.
    unsafe {
        let props = SDL_CreateProperties();
        if props.0 != 0 {
            let _ = SDL_SetNumberProperty(
                props,
                SDL_PROP_TEXTURE_CREATE_FORMAT_NUMBER,
                i64::from(pixel_format.0),
            );
            let _ = SDL_SetNumberProperty(
                props,
                SDL_PROP_TEXTURE_CREATE_ACCESS_NUMBER,
                i64::from(SDL_TEXTUREACCESS_STREAMING.0),
            );
            let _ = SDL_SetNumberProperty(
                props,
                SDL_PROP_TEXTURE_CREATE_WIDTH_NUMBER,
                i64::from(width),
            );
            let _ = SDL_SetNumberProperty(
                props,
                SDL_PROP_TEXTURE_CREATE_HEIGHT_NUMBER,
                i64::from(height),
            );
            let _ = SDL_SetNumberProperty(
                props,
                SDL_PROP_TEXTURE_CREATE_COLORSPACE_NUMBER,
                i64::from(colorspace.0),
            );
            let tex = SDL_CreateTextureWithProperties(renderer, props);
            SDL_DestroyProperties(props);
            if !tex.is_null() {
                let _ = SDL_SetTextureScaleMode(tex, SDL_SCALEMODE_LINEAR);
                return tex;
            }
        }
        let tex = SDL_CreateTexture(
            renderer,
            pixel_format,
            SDL_TEXTUREACCESS_STREAMING,
            width as i32,
            height as i32,
        );
        if !tex.is_null() {
            let _ = SDL_SetTextureScaleMode(tex, SDL_SCALEMODE_LINEAR);
        }
        tex
    }
}

impl SdlWindowBackend {
    fn update_window_frame(
        &mut self,
        handle: NativeWindowId,
        frame: &DecodedWorkFrame,
        view_size: ViewSize,
        layout: Option<ViewLayout>,
        present: bool,
    ) -> bool {
        let Some(managed) = self.windows.get_mut(&handle) else {
            return false;
        };
        if managed.renderer.is_null() || frame.width == 0 || frame.height == 0 {
            return false;
        }
        let (pixel_format, colorspace) = match &frame.pixels {
            DecodedWorkPixels::Yuv420p {
                full_range,
                colorspace,
                ..
            } => (
                SDL_PIXELFORMAT_IYUV,
                sdl_colorspace_for_yuv(*colorspace, *full_range),
            ),
            DecodedWorkPixels::Nv12 {
                full_range,
                colorspace,
                ..
            } => (
                SDL_PIXELFORMAT_NV12,
                sdl_colorspace_for_yuv(*colorspace, *full_range),
            ),
            DecodedWorkPixels::Rgba32 { .. } => (SDL_PIXELFORMAT_RGBA32, SDL_COLORSPACE_SRGB),
        };

        let needs_new = managed.texture.as_ref().is_none_or(|t| {
            t.width != frame.width
                || t.height != frame.height
                || t.pixel_format != pixel_format
                || t.colorspace != colorspace
        });
        if needs_new {
            if let Some(old) = managed.texture.take() {
                // SAFETY: `old.raw` was created on `managed.renderer`.
                unsafe { SDL_DestroyTexture(old.raw) };
            }
            let raw = create_sdl_surface_texture(
                managed.renderer,
                frame.width,
                frame.height,
                pixel_format,
                colorspace,
            );
            if raw.is_null() {
                return false;
            }
            managed.texture = Some(SdlWindowTexture {
                raw,
                width: frame.width,
                height: frame.height,
                pixel_format,
                colorspace,
            });
        }

        let Some(tex) = managed.texture.as_ref() else {
            return false;
        };

        // SAFETY: `tex.raw` matches the exact pixel format and dimensions of `frame.pixels`.
        let uploaded = unsafe {
            match &frame.pixels {
                DecodedWorkPixels::Yuv420p {
                    y,
                    u,
                    v,
                    y_pitch,
                    uv_pitch,
                    ..
                } => SDL_UpdateYUVTexture(
                    tex.raw,
                    std::ptr::null(),
                    y.as_ptr(),
                    *y_pitch as i32,
                    u.as_ptr(),
                    *uv_pitch as i32,
                    v.as_ptr(),
                    *uv_pitch as i32,
                ),
                DecodedWorkPixels::Nv12 {
                    y,
                    uv,
                    y_pitch,
                    uv_pitch,
                    ..
                } => SDL_UpdateNVTexture(
                    tex.raw,
                    std::ptr::null(),
                    y.as_ptr(),
                    *y_pitch as i32,
                    uv.as_ptr(),
                    *uv_pitch as i32,
                ),
                DecodedWorkPixels::Rgba32 { bytes, pitch } => SDL_UpdateTexture(
                    tex.raw,
                    std::ptr::null(),
                    bytes.as_ptr().cast(),
                    *pitch as i32,
                ),
            }
        };
        if !uploaded {
            return false;
        }

        // SAFETY: compute fitted layout rect for this renderer; only clear/draw/present when requested.
        unsafe {
            let mut out_w: i32 = 0;
            let mut out_h: i32 = 0;
            let has_out = SDL_GetCurrentRenderOutputSize(managed.renderer, &mut out_w, &mut out_h)
                && out_w > 0
                && out_h > 0;
            let dst = if let (Some(lay), true) = (
                layout,
                has_out && view_size.width > 0 && view_size.height > 0,
            ) {
                let sx = out_w as f32 / view_size.width as f32;
                let sy = out_h as f32 / view_size.height as f32;
                Some(SDL_FRect {
                    x: lay.content_x * sx,
                    y: lay.content_y * sy,
                    w: lay.content_width * sx,
                    h: lay.content_height * sy,
                })
            } else {
                None
            };
            managed.last_dst = dst;
            if !present {
                return true;
            }
            let _ = SDL_SetRenderDrawColor(managed.renderer, 0, 0, 0, 255);
            let _ = SDL_RenderClear(managed.renderer);
            let dst_ptr = managed
                .last_dst
                .as_ref()
                .map_or(std::ptr::null(), |r| r as *const SDL_FRect);
            SDL_RenderTexture(managed.renderer, tex.raw, std::ptr::null(), dst_ptr)
                && SDL_RenderPresent(managed.renderer)
        }
    }
}

impl NativeWindowBackend for SdlWindowBackend {
    fn create_window(
        &mut self,
        desc: &SurfaceWindowDescriptor,
        parent: Option<NativeWindowId>,
    ) -> Result<NativeWindowId, String> {
        // Guard against calling `SDL_CreateWindow` before `SDL_Init(SDL_INIT_VIDEO)`
        // (for instance in headless tests where SDL3 video is uninitialized, which
        // would otherwise implicitly initialize SDL video concurrently across threads).
        // SAFETY: `SDL_WasInit` is a lock-free query of SDL subsystem initialization state.
        if unsafe { SDL_WasInit(SDL_INIT_VIDEO) } & SDL_INIT_VIDEO == 0 {
            return Err("SDL video subsystem is not initialized".to_owned());
        }
        let title = CString::new(desc.title.as_str()).unwrap_or_else(|_| c"Nightjar Work".into());
        let width = desc.bounds.width.clamp(160, 16_384) as i32;
        let height = desc.bounds.height.clamp(120, 16_384) as i32;
        let mut flags = SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY;
        if !desc.visible {
            flags |= SDL_WINDOW_HIDDEN;
        }
        // SAFETY: called on the UI thread after SDL_Init.
        let win = unsafe { SDL_CreateWindow(title.as_ptr(), width, height, flags) };
        if win.is_null() {
            return Err(nightjar_desktop_media::sdl::error());
        }
        // SAFETY: `win` is non-null and owned by this backend until `destroy_window`.
        let (renderer, initial_logical) = unsafe {
            let density = SDL_GetWindowPixelDensity(win);
            let logical = logical_window_size(desc.bounds, density);
            if density.is_finite() && (density - 1.0).abs() > 0.01 {
                let _ = SDL_SetWindowSize(win, logical.0, logical.1);
            }
            SDL_SetWindowPosition(win, desc.bounds.x, desc.bounds.y);
            if let Some(parent_id) = parent
                && let Some(parent_win) = self.windows.get(&parent_id).map(|m| m.window)
            {
                let _ = SDL_SetWindowParent(win, parent_win);
                if desc.modal {
                    let _ = SDL_SetWindowModal(win, true);
                }
            }
            let mut r = SDL_CreateRenderer(win, std::ptr::null());
            if r.is_null() {
                r = SDL_CreateRenderer(win, c"software".as_ptr());
            }
            if !r.is_null() {
                // Disable per-window V-Sync on auxiliary Work surface renderers to avoid N×V-Sync stalls.
                let _ = SDL_SetRenderVSync(r, 0);
                // Present opaque black immediately so zero uninitialized pixels ever appear.
                let _ = SDL_SetRenderDrawColor(r, 0, 0, 0, 255);
                let _ = SDL_RenderClear(r);
                let _ = SDL_RenderPresent(r);
            }
            (r, logical)
        };
        // SAFETY: `win` is a live main-thread `SDL_Window` just created above.
        let sdl_id = unsafe { SDL_GetWindowID(win) }.0;
        let handle = NativeWindowId(self.next_handle);
        self.next_handle = self.next_handle.saturating_add(1);
        let actual_parent = parent.filter(|pid| self.windows.contains_key(pid));
        self.windows.insert(
            handle,
            SdlManagedWindow {
                window: win,
                renderer,
                texture: None,
                last_dst: None,
                parent: actual_parent,
                last_remote_bounds: desc.bounds,
                last_remote_logical: initial_logical,
                last_modal: desc.modal,
                last_minimized: desc.minimized,
            },
        );
        if sdl_id != 0 {
            self.sdl_id_to_handle.insert(sdl_id, handle);
        }
        Ok(handle)
    }

    fn update_window(&mut self, handle: NativeWindowId, desc: &SurfaceWindowDescriptor) {
        let Some(managed) = self.windows.get_mut(&handle) else {
            return;
        };
        let win = managed.window;
        let prev_bounds = managed.last_remote_bounds;
        let prev_remote_logical = managed.last_remote_logical;
        let prev_modal = managed.last_modal;
        let prev_minimized = managed.last_minimized;
        // SAFETY: live main-thread SDL_Window owned by this backend.
        let resized_logical = unsafe {
            let density = SDL_GetWindowPixelDensity(win);
            let (mut cur_w, mut cur_h) = (0, 0);
            let cur_size = SDL_GetWindowSize(win, &mut cur_w, &mut cur_h).then_some((cur_w, cur_h));
            let next_logical =
                if should_resize_on_update(prev_bounds, prev_remote_logical, desc, cur_size) {
                    let (width, height) = logical_window_size(desc.bounds, density);
                    let _ = SDL_SetWindowSize(win, width, height);
                    Some((width, height))
                } else {
                    None
                };
            if desc.modal != prev_modal {
                let _ = SDL_SetWindowModal(win, desc.modal);
            }
            if desc.minimized && !prev_minimized {
                let _ = SDL_MinimizeWindow(win);
            } else if !desc.minimized && prev_minimized {
                let _ = SDL_RestoreWindow(win);
            }
            next_logical
        };
        managed.last_remote_bounds = desc.bounds;
        if let Some(logical) = resized_logical {
            managed.last_remote_logical = logical;
        }
        managed.last_modal = desc.modal;
        managed.last_minimized = desc.minimized;
    }

    fn set_parent(&mut self, handle: NativeWindowId, parent: Option<NativeWindowId>) {
        let Some(win) = self.windows.get(&handle).map(|m| m.window) else {
            return;
        };
        let valid_parent = parent.filter(|pid| *pid != handle && self.windows.contains_key(pid));
        let parent_ptr = valid_parent
            .and_then(|pid| self.windows.get(&pid).map(|m| m.window))
            .unwrap_or(std::ptr::null_mut());
        // SAFETY: live main-thread `SDL_Window` pointers owned exclusively by this backend.
        unsafe {
            let _ = SDL_SetWindowParent(win, parent_ptr);
        }
        if let Some(managed) = self.windows.get_mut(&handle) {
            managed.parent = valid_parent;
        }
    }

    fn set_visible(&mut self, handle: NativeWindowId, visible: bool) {
        let Some(win) = self.windows.get(&handle).map(|m| m.window) else {
            return;
        };
        // SAFETY: live main-thread SDL_Window owned by this backend.
        unsafe {
            if visible {
                let _ = SDL_ShowWindow(win);
            } else {
                let _ = SDL_HideWindow(win);
            }
        }
    }

    fn focus_window(&mut self, handle: NativeWindowId) {
        let Some(win) = self.windows.get(&handle).map(|m| m.window) else {
            return;
        };
        // SAFETY: live main-thread SDL_Window owned by this backend.
        unsafe {
            let _ = SDL_RaiseWindow(win);
        }
    }

    fn set_title(&mut self, handle: NativeWindowId, title: &str) {
        let Some(win) = self.windows.get(&handle).map(|m| m.window) else {
            return;
        };
        if let Ok(cstr) = CString::new(title) {
            // SAFETY: live main-thread SDL_Window owned by this backend.
            unsafe {
                let _ = SDL_SetWindowTitle(win, cstr.as_ptr());
            }
        }
    }

    fn present_window_frame(
        &mut self,
        handle: NativeWindowId,
        frame: &DecodedWorkFrame,
        view_size: ViewSize,
        layout: Option<ViewLayout>,
    ) -> bool {
        self.update_window_frame(handle, frame, view_size, layout, true)
    }

    fn upload_window_frame(
        &mut self,
        handle: NativeWindowId,
        frame: &DecodedWorkFrame,
        view_size: ViewSize,
        layout: Option<ViewLayout>,
    ) -> bool {
        self.update_window_frame(handle, frame, view_size, layout, false)
    }

    fn clear_window_frame(&mut self, handle: NativeWindowId) {
        let Some(managed) = self.windows.get_mut(&handle) else {
            return;
        };
        // Immediately drop GPU texture so zero stale pixels can remain in VRAM.
        managed.last_dst = None;
        if let Some(old) = managed.texture.take() {
            // SAFETY: `old.raw` was created on `managed.renderer`.
            unsafe { SDL_DestroyTexture(old.raw) };
        }
        if !managed.renderer.is_null() {
            // SAFETY: `managed.renderer` is a live main-thread `SDL_Renderer` owned by this window
            // (checked non-null above) and is cleared immediately to opaque black to wipe pixels.
            unsafe {
                let _ = SDL_SetRenderDrawColor(managed.renderer, 0, 0, 0, 255);
                let _ = SDL_RenderClear(managed.renderer);
                let _ = SDL_RenderPresent(managed.renderer);
            }
        }
    }

    fn destroy_window(&mut self, handle: NativeWindowId) {
        // H1: defensively detach any remaining child windows from `handle` BEFORE calling
        // `SDL_DestroyWindow`, so SDL never recursively destroys children behind our back
        // and leaves dangling pointers in `self.windows`.
        for child in self.windows.values_mut() {
            if child.parent == Some(handle) {
                child.parent = None;
                // SAFETY: `child.window` is a live main-thread `SDL_Window` owned by this backend.
                unsafe {
                    let _ = SDL_SetWindowParent(child.window, std::ptr::null_mut());
                }
            }
        }
        if let Some(mut managed) = self.windows.remove(&handle) {
            if let Some(tex) = managed.texture.take() {
                // SAFETY: `tex.raw` belongs to `managed.renderer`, destroyed before renderer.
                unsafe { SDL_DestroyTexture(tex.raw) };
            }
            if !managed.renderer.is_null() {
                // SAFETY: destroy renderer before its owning `SDL_Window`.
                unsafe { SDL_DestroyRenderer(managed.renderer) };
            }
            // SAFETY: live main-thread `SDL_Window` owned by this backend.
            let sdl_id = unsafe { SDL_GetWindowID(managed.window) }.0;
            self.sdl_id_to_handle.remove(&sdl_id);
            // SAFETY: all textures, renderer, and child parent links have been detached/destroyed.
            unsafe { SDL_DestroyWindow(managed.window) };
        }
    }
}

impl Drop for SdlWindowBackend {
    fn drop(&mut self) {
        // H1: destroy child windows before parent windows in reverse topological order.
        let mut ordered = Vec::with_capacity(self.windows.len());
        let mut remaining: BTreeMap<NativeWindowId, Option<NativeWindowId>> =
            self.windows.iter().map(|(&id, m)| (id, m.parent)).collect();
        while !remaining.is_empty() {
            let parents: BTreeSet<NativeWindowId> = remaining.values().filter_map(|p| *p).collect();
            let leaves: Vec<NativeWindowId> = remaining
                .keys()
                .copied()
                .filter(|id| !parents.contains(id))
                .collect();
            if leaves.is_empty() {
                ordered.extend(remaining.keys().copied());
                break;
            }
            for leaf in leaves {
                remaining.remove(&leaf);
                ordered.push(leaf);
            }
        }
        for handle in ordered {
            self.destroy_window(handle);
        }
    }
}

struct ManagedSurface {
    handle: NativeWindowId,
    desc: SurfaceWindowDescriptor,
}

/// Summary of one [`MultiWindowManager::reconcile_snapshot`] pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub created: Vec<SurfaceKey>,
    pub updated: Vec<SurfaceKey>,
    pub destroyed: Vec<SurfaceKey>,
    pub failed_creations: Vec<(SurfaceKey, String)>,
    pub release: ReleaseReport,
}

/// Multi-window surface registry reconciling [`SurfaceSnapshot`]s with a
/// [`NativeWindowBackend`] and [`WindowController`].
pub struct MultiWindowManager<B: NativeWindowBackend> {
    backend: B,
    presentation: PresentationMode,
    surfaces: BTreeMap<SurfaceKey, ManagedSurface>,
    handle_to_surface: BTreeMap<NativeWindowId, SurfaceKey>,
}

impl<B: NativeWindowBackend> MultiWindowManager<B> {
    #[cfg(test)]
    pub fn new(backend: B) -> Self {
        Self::with_presentation(backend, PresentationMode::Desktop)
    }

    /// Creates a [`MultiWindowManager`] initialized to the authoritative attachment ticket
    /// presentation mode (B5: never defaulting `"apps"` tickets to `Desktop`).
    pub fn with_presentation(backend: B, presentation: PresentationMode) -> Self {
        Self {
            backend,
            presentation,
            surfaces: BTreeMap::new(),
            handle_to_surface: BTreeMap::new(),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn presentation(&self) -> PresentationMode {
        self.presentation
    }

    pub fn surface_count(&self) -> usize {
        self.surfaces.len()
    }

    pub fn descriptor(&self, key: SurfaceKey) -> Option<&SurfaceWindowDescriptor> {
        self.surfaces.get(&key).map(|m| &m.desc)
    }

    pub fn handle_for(&self, key: SurfaceKey) -> Option<NativeWindowId> {
        self.surfaces.get(&key).map(|m| m.handle)
    }

    pub fn surface_for_handle(&self, handle: NativeWindowId) -> Option<SurfaceKey> {
        self.handle_to_surface.get(&handle).copied()
    }

    pub fn surface_keys(&self) -> Vec<SurfaceKey> {
        self.surfaces.keys().copied().collect()
    }

    #[cfg(test)]
    pub fn visible_surfaces(&self) -> Vec<SurfaceKey> {
        self.surfaces
            .iter()
            .filter_map(|(&key, managed)| managed.desc.visible.then_some(key))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn register_headless_surface_for_test(
        &mut self,
        surface: &Surface,
        focused: bool,
    ) -> NativeWindowId {
        let next_id = self
            .handle_to_surface
            .keys()
            .map(|h| h.0)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let handle = NativeWindowId(next_id);
        let view_size = ViewSize {
            width: surface.bounds.width,
            height: surface.bounds.height,
        };
        let desc = SurfaceWindowDescriptor {
            key: surface.key,
            kind: surface.kind,
            parent: surface.parent,
            modal: surface.modal,
            bounds: surface.bounds,
            scale_pct: surface.scale_pct,
            view_size,
            layout: surface.fit_in(view_size).ok(),
            visible: true,
            minimized: false,
            focused,
            presented_revision: None,
            frame_cleared: false,
            title: default_surface_title(surface),
        };
        self.handle_to_surface.insert(handle, surface.key);
        self.surfaces
            .insert(surface.key, ManagedSurface { handle, desc });
        handle
    }

    /// Reconciles a host [`SurfaceSnapshot`] atomically through `controller` and
    /// syncs native window creation, dialog parenting, geometry updates, and removal.
    #[cfg(test)]
    pub fn reconcile_snapshot(
        &mut self,
        controller: &mut WindowController,
        snapshot: SurfaceSnapshot,
    ) -> Result<ReconcileReport, WindowError> {
        self.reconcile_snapshot_with_hook(controller, snapshot, |_| {})
    }

    /// Reconciles a host [`SurfaceSnapshot`], invoking `before_destroy` with all handles
    /// about to be destroyed STRICTLY BEFORE any renderer/window destruction (H1).
    pub fn reconcile_snapshot_with_hook(
        &mut self,
        controller: &mut WindowController,
        snapshot: SurfaceSnapshot,
        before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> Result<ReconcileReport, WindowError> {
        let release = controller.apply_snapshot(snapshot)?;
        let mut report = self.sync_from_controller_with_hook(controller, before_destroy);
        report.release = release;
        Ok(report)
    }

    /// Reconciles native windows directly from `controller.snapshot()` WITHOUT calling
    /// `controller.apply_snapshot` (used after `work_video::Negotiation::accept` has already
    /// installed the host-authenticated track snapshot into `WindowController`, B1).
    /// Empty or absent snapshots clear and destroy all previously managed surfaces.
    /// Invokes `before_destroy` STRICTLY BEFORE any managed window or SDL renderer is
    /// destroyed so overlay GUI textures are freed first (H1).
    pub fn sync_from_controller_with_hook(
        &mut self,
        controller: &WindowController,
        mut before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> ReconcileReport {
        let Some(applied) = controller.snapshot().cloned() else {
            let destroyed = self.destroy_all_returning_keys_with_hook(&mut before_destroy);
            return ReconcileReport {
                destroyed,
                ..Default::default()
            };
        };
        if applied.surfaces.is_empty() {
            let destroyed = self.destroy_all_returning_keys_with_hook(&mut before_destroy);
            return ReconcileReport {
                destroyed,
                ..Default::default()
            };
        }
        let focused = controller.focused();
        let mut report = ReconcileReport::default();

        let live_keys: BTreeSet<SurfaceKey> = applied.surfaces.iter().map(|s| s.key).collect();
        // H1: destroy removed or re-incarnated surfaces in strict children-before-parents order,
        // releasing any renderer-owned overlay GUI textures BEFORE `SDL_DestroyRenderer`!
        let stale: Vec<SurfaceKey> = self
            .surfaces
            .keys()
            .copied()
            .filter(|k| !live_keys.contains(k))
            .collect();
        let stale_ordered = order_children_first(&self.surfaces, &stale);
        let handles_to_destroy: Vec<NativeWindowId> = stale_ordered
            .iter()
            .filter_map(|k| self.surfaces.get(k).map(|m| m.handle))
            .collect();
        if !handles_to_destroy.is_empty() {
            before_destroy(&handles_to_destroy);
        }
        for key in stale_ordered {
            if let Some(managed) = self.surfaces.remove(&key) {
                self.handle_to_surface.remove(&managed.handle);
                self.backend.clear_window_frame(managed.handle);
                self.backend.destroy_window(managed.handle);
                report.destroyed.push(key);
            }
        }

        let has_monitors = applied
            .surfaces
            .iter()
            .any(|s| s.kind == SurfaceKind::Monitor);
        let total_surfaces = applied.surfaces.len();

        // Order parents before child dialogs so `parent_handle` always exists at creation.
        let ordered = order_parents_first(&applied.surfaces);
        for surface in ordered {
            let visible =
                surface_visible_in_mode(surface, self.presentation, has_monitors, total_surfaces);
            let parent_handle = surface.parent.and_then(|p| self.handle_for(p));
            let is_focused = focused == Some(surface.key);
            let view_size = ViewSize {
                width: surface.bounds.width,
                height: surface.bounds.height,
            };
            let layout = surface.fit_in(view_size).ok();

            if let Some(existing) = self.surfaces.get_mut(&surface.key) {
                let parent_changed = existing.desc.parent != surface.parent;
                let visibility_changed = existing.desc.visible != visible;
                let prev_bounds = existing.desc.bounds;
                let geom_changed = prev_bounds != surface.bounds
                    || existing.desc.scale_pct != surface.scale_pct
                    || existing.desc.modal != surface.modal;
                let view_was_remote_default = existing.desc.view_size.width == prev_bounds.width
                    && existing.desc.view_size.height == prev_bounds.height;
                existing.desc.kind = surface.kind;
                existing.desc.parent = surface.parent;
                existing.desc.modal = surface.modal;
                existing.desc.bounds = surface.bounds;
                existing.desc.scale_pct = surface.scale_pct;
                existing.desc.visible = visible;
                existing.desc.focused = is_focused;
                if geom_changed {
                    existing.desc.presented_revision = None;
                    // Pass `existing.desc` while `view_size` still reflects the current
                    // viewport before this remote resize so backends compare it against the
                    // previous remote logical size (not the newly arriving remote bounds).
                    self.backend.update_window(existing.handle, &existing.desc);
                }
                // Preserve a locally resized viewport across remote updates; advance
                // `view_size` automatically only when it still matched the previous remote bounds.
                if view_was_remote_default {
                    existing.desc.view_size = view_size;
                }
                existing.desc.layout = surface.fit_in(existing.desc.view_size).ok();
                if parent_changed {
                    self.backend.set_parent(existing.handle, parent_handle);
                }
                if visibility_changed {
                    self.backend.set_visible(existing.handle, visible);
                }
                if geom_changed || parent_changed || visibility_changed {
                    report.updated.push(surface.key);
                }
            } else {
                let desc = SurfaceWindowDescriptor {
                    key: surface.key,
                    kind: surface.kind,
                    parent: surface.parent,
                    modal: surface.modal,
                    bounds: surface.bounds,
                    scale_pct: surface.scale_pct,
                    view_size,
                    layout,
                    visible,
                    minimized: false,
                    focused: is_focused,
                    presented_revision: None,
                    frame_cleared: true,
                    title: default_surface_title(surface),
                };
                match self.backend.create_window(&desc, parent_handle) {
                    Ok(handle) => {
                        self.handle_to_surface.insert(handle, surface.key);
                        self.surfaces
                            .insert(surface.key, ManagedSurface { handle, desc });
                        report.created.push(surface.key);
                    }
                    Err(error) => {
                        report.failed_creations.push((surface.key, error));
                    }
                }
            }
        }

        if let Some(focus_key) = focused
            && let Some(managed) = self.surfaces.get(&focus_key)
            && managed.desc.visible
        {
            self.backend.focus_window(managed.handle);
        }

        report
    }

    /// Switches presentation mode seamlessly (`Desktop` <-> `AppWindows` <-> `SingleMonitor`)
    /// without ending the `WorkSession` or tearing down the attachment.
    pub fn set_presentation_mode(&mut self, mode: PresentationMode) {
        if self.presentation == mode {
            return;
        }
        self.presentation = mode;
        let has_monitors = self
            .surfaces
            .values()
            .any(|m| m.desc.kind == SurfaceKind::Monitor);
        let total_surfaces = self.surfaces.len();
        for managed in self.surfaces.values_mut() {
            let synthetic = Surface {
                key: managed.desc.key,
                kind: managed.desc.kind,
                parent: managed.desc.parent,
                modal: managed.desc.modal,
                bounds: managed.desc.bounds,
                scale_pct: managed.desc.scale_pct,
            };
            let next_visible =
                surface_visible_in_mode(&synthetic, mode, has_monitors, total_surfaces);
            if managed.desc.visible != next_visible {
                managed.desc.visible = next_visible;
                self.backend.set_visible(managed.handle, next_visible);
            }
        }
    }

    /// Updates cached presentation receipt revision after `work_video::Video::present`
    /// has already recorded the presentation receipt on `WindowController` (B1).
    pub fn mark_presented_revision(&mut self, surface: SurfaceKey, revision: u64) {
        if let Some(managed) = self.surfaces.get_mut(&surface) {
            managed.desc.presented_revision = Some(revision);
            managed.desc.frame_cleared = false;
        }
    }

    /// Records a presented frame on `frame.surface` through `controller`.
    #[cfg(test)]
    pub fn accept_surface_frame(
        &mut self,
        controller: &mut WindowController,
        frame: SurfaceFrame,
    ) -> Result<(), WindowError> {
        controller.accept_surface_frame(frame)?;
        if let Some(managed) = self.surfaces.get_mut(&frame.surface) {
            managed.desc.presented_revision = Some(frame.revision);
            managed.desc.frame_cleared = false;
        }
        Ok(())
    }

    /// Routes native window focus through `controller` (respecting modal dialog trees).
    pub fn focus_surface(
        &mut self,
        controller: &mut WindowController,
        target: SurfaceKey,
    ) -> Result<FocusChange, WindowError> {
        let change = controller.focus_surface(target)?;
        for (&key, managed) in &mut self.surfaces {
            managed.desc.focused = change.current == Some(key);
        }
        if let Some(actual) = change.current
            && let Some(managed) = self.surfaces.get(&actual)
            && managed.desc.visible
        {
            self.backend.focus_window(managed.handle);
        }
        Ok(change)
    }

    /// Updates local cached viewport size and letterbox layout WITHOUT queuing a wire
    /// `WindowAction::Resize` (which `work_input` rejects, H8).
    pub fn update_local_viewport(&mut self, key: SurfaceKey, width: u32, height: u32) {
        if let Some(managed) = self.surfaces.get_mut(&key) {
            managed.desc.view_size = ViewSize {
                width: width.max(1),
                height: height.max(1),
            };
            let synthetic = Surface {
                key: managed.desc.key,
                kind: managed.desc.kind,
                parent: managed.desc.parent,
                modal: managed.desc.modal,
                bounds: managed.desc.bounds,
                scale_pct: managed.desc.scale_pct,
            };
            managed.desc.layout = synthetic.fit_in(managed.desc.view_size).ok();
        }
    }

    /// Updates local minimized flag WITHOUT queuing a wire `WindowAction::Minimize` (H8).
    pub fn set_local_minimized(&mut self, key: SurfaceKey, minimized: bool) {
        if let Some(managed) = self.surfaces.get_mut(&key) {
            managed.desc.minimized = minimized;
        }
    }

    /// Forwards a local window resize into `controller` and updates the cached viewport layout.
    #[cfg(test)]
    pub fn handle_resize(
        &mut self,
        controller: &mut WindowController,
        key: SurfaceKey,
        width: u32,
        height: u32,
    ) -> Result<InputId, WindowError> {
        let id = controller.queue_action(key, WindowAction::Resize { width, height })?;
        if let Some(managed) = self.surfaces.get_mut(&key) {
            managed.desc.view_size = ViewSize { width, height };
            let synthetic = Surface {
                key: managed.desc.key,
                kind: managed.desc.kind,
                parent: managed.desc.parent,
                modal: managed.desc.modal,
                bounds: managed.desc.bounds,
                scale_pct: managed.desc.scale_pct,
            };
            managed.desc.layout = synthetic.fit_in(managed.desc.view_size).ok();
        }
        Ok(id)
    }

    /// Updates the window title for one managed surface (e.g. when an approved app name resolves).
    pub fn set_surface_title(&mut self, key: SurfaceKey, title: String) {
        if let Some(managed) = self.surfaces.get_mut(&key)
            && managed.desc.title != title
        {
            managed.desc.title = title;
            self.backend.set_title(managed.handle, &managed.desc.title);
        }
    }

    /// Returns the currently focused visible surface key, if any.
    pub fn focused_visible_surface(&self) -> Option<SurfaceKey> {
        self.surfaces
            .iter()
            .find_map(|(&key, m)| (m.desc.visible && m.desc.focused).then_some(key))
            .or_else(|| {
                self.surfaces
                    .iter()
                    .find_map(|(&key, m)| m.desc.visible.then_some(key))
            })
    }

    /// Records a local window move/snap position on `key` (updating cached descriptor bounds).
    pub fn handle_move(&mut self, key: SurfaceKey, x: i32, y: i32) {
        if let Some(managed) = self.surfaces.get_mut(&key) {
            managed.desc.bounds.x = x;
            managed.desc.bounds.y = y;
        }
    }

    /// Marks a minimized surface window as restored.
    pub fn handle_restore(&mut self, key: SurfaceKey) {
        if let Some(managed) = self.surfaces.get_mut(&key) {
            managed.desc.minimized = false;
        }
    }

    /// Forwards a local window close request into `controller`.
    #[cfg(test)]
    pub fn handle_close(
        &mut self,
        controller: &mut WindowController,
        key: SurfaceKey,
    ) -> Result<InputId, WindowError> {
        controller.queue_action(key, WindowAction::Close)
    }

    /// Maps a local viewport coordinate `(x, y)` on `key` to host physical and DPI-logical pixels.
    /// Returns `Ok(None)` inside letterbox black bars.
    pub fn map_pointer(
        &self,
        controller: &WindowController,
        key: SurfaceKey,
        x: f32,
        y: f32,
    ) -> Result<Option<SurfacePoint>, WindowError> {
        let view = self
            .surfaces
            .get(&key)
            .map(|m| m.desc.view_size)
            .ok_or(WindowError::UnknownSurface)?;
        controller.map_pointer(key, view, x, y)
    }

    /// Queues a mapped pointer event for `key` using its current local viewport size.
    pub fn queue_pointer(
        &self,
        controller: &mut WindowController,
        key: SurfaceKey,
        x: f32,
        y: f32,
        action: PointerAction,
    ) -> Result<InputId, WindowError> {
        let view = self
            .surfaces
            .get(&key)
            .map(|m| m.desc.view_size)
            .ok_or(WindowError::UnknownSurface)?;
        controller.queue_pointer(key, view, x, y, action)
    }

    /// Uploads decoded pixels onto `key`'s native window texture without clearing or
    /// presenting, so the focused toolbar overlay pass presents video + toolbar once.
    pub fn upload_decoded_frame(&mut self, key: SurfaceKey, frame: &DecodedWorkFrame) -> bool {
        let Some(managed) = self.surfaces.get_mut(&key) else {
            return false;
        };
        if !managed.desc.visible {
            return false;
        }
        let uploaded = self.backend.upload_window_frame(
            managed.handle,
            frame,
            managed.desc.view_size,
            managed.desc.layout,
        );
        if uploaded {
            managed.desc.frame_cleared = false;
        }
        uploaded
    }

    /// Uploads and presents a decoded frame on `key`'s native window, preserving its
    /// aspect-ratio letterbox layout. Returns `false` if the surface is unknown or hidden.
    pub fn present_decoded_frame(&mut self, key: SurfaceKey, frame: &DecodedWorkFrame) -> bool {
        let Some(managed) = self.surfaces.get_mut(&key) else {
            return false;
        };
        if !managed.desc.visible {
            return false;
        }
        let presented = self.backend.present_window_frame(
            managed.handle,
            frame,
            managed.desc.view_size,
            managed.desc.layout,
        );
        if presented {
            managed.desc.frame_cleared = false;
        }
        presented
    }

    /// Immediately clears presented pixels on one managed surface window.
    pub fn clear_surface_frame(&mut self, key: SurfaceKey) {
        if let Some(managed) = self.surfaces.get_mut(&key) {
            managed.desc.frame_cleared = true;
            managed.desc.presented_revision = None;
            self.backend.clear_window_frame(managed.handle);
        }
    }

    /// Immediately clears presented frames across all managed windows (e.g. on focus loss,
    /// ReleaseInput, disconnect, handoff, or revocation).
    pub fn clear_all_frames(&mut self) {
        for managed in self.surfaces.values_mut() {
            managed.desc.frame_cleared = true;
            managed.desc.presented_revision = None;
            self.backend.clear_window_frame(managed.handle);
        }
    }

    fn destroy_all_returning_keys_with_hook(
        &mut self,
        mut before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> Vec<SurfaceKey> {
        let all_keys: Vec<SurfaceKey> = self.surfaces.keys().copied().collect();
        let ordered = order_children_first(&self.surfaces, &all_keys);
        let handles_to_destroy: Vec<NativeWindowId> = ordered
            .iter()
            .filter_map(|k| self.surfaces.get(k).map(|m| m.handle))
            .collect();
        if !handles_to_destroy.is_empty() {
            before_destroy(&handles_to_destroy);
        }
        self.handle_to_surface.clear();
        for key in &ordered {
            if let Some(managed) = self.surfaces.remove(key) {
                self.backend.clear_window_frame(managed.handle);
                self.backend.destroy_window(managed.handle);
            }
        }
        ordered
    }

    /// Immediately clears frames and destroys every managed native window in strict
    /// children-before-parents order, invoking `before_destroy` STRICTLY BEFORE any
    /// window/renderer destruction (H1).
    pub fn destroy_all_with_hook(&mut self, before_destroy: impl FnMut(&[NativeWindowId])) {
        let _ = self.destroy_all_returning_keys_with_hook(before_destroy);
    }

    /// Immediately clears frames and destroys every managed native window in strict
    /// children-before-parents order (H1).
    #[cfg(test)]
    pub fn destroy_all(&mut self) {
        self.destroy_all_with_hook(|_| {});
    }
}

fn surface_visible_in_mode(
    surface: &Surface,
    mode: PresentationMode,
    has_monitors: bool,
    total_surfaces: usize,
) -> bool {
    match mode {
        PresentationMode::Desktop => {
            if has_monitors {
                matches!(surface.kind, SurfaceKind::Monitor)
            } else {
                // Host-authenticated `work_video` tracks are stamped `SurfaceKind::Application`;
                // keep them visible in Desktop mode when no separate synthetic Monitor surface exists.
                true
            }
        }
        PresentationMode::AppWindows => {
            matches!(surface.kind, SurfaceKind::Application | SurfaceKind::Dialog)
        }
        PresentationMode::SingleMonitor { display_id } => {
            if has_monitors {
                surface.kind == SurfaceKind::Monitor && surface.key.window.raw() == display_id
            } else {
                surface.key.window.raw() == display_id || total_surfaces == 1
            }
        }
    }
}

fn order_children_first(
    surfaces: &BTreeMap<SurfaceKey, ManagedSurface>,
    subset: &[SurfaceKey],
) -> Vec<SurfaceKey> {
    let mut remaining: BTreeSet<SurfaceKey> = subset.iter().copied().collect();
    let mut ordered = Vec::with_capacity(remaining.len());
    while !remaining.is_empty() {
        let parents_in_remaining: BTreeSet<SurfaceKey> = remaining
            .iter()
            .filter_map(|key| surfaces.get(key).and_then(|m| m.desc.parent))
            .filter(|parent| remaining.contains(parent))
            .collect();
        let leaves: Vec<SurfaceKey> = remaining
            .iter()
            .copied()
            .filter(|key| !parents_in_remaining.contains(key))
            .collect();
        if leaves.is_empty() {
            ordered.extend(remaining.iter().copied());
            break;
        }
        for leaf in leaves {
            remaining.remove(&leaf);
            ordered.push(leaf);
        }
    }
    ordered
}

fn default_surface_title(surface: &Surface) -> String {
    match surface.kind {
        SurfaceKind::Monitor => format!("Workstation Display {}", surface.key.window.raw()),
        SurfaceKind::Application => format!("Work App {}", surface.key.window.raw()),
        SurfaceKind::Dialog => format!("Work Dialog {}", surface.key.window.raw()),
    }
}

fn order_parents_first(surfaces: &[Surface]) -> Vec<&Surface> {
    let mut ordered = Vec::with_capacity(surfaces.len());
    let mut added = BTreeSet::new();
    for _ in 0..=surfaces.len() {
        let before = ordered.len();
        for s in surfaces {
            if added.contains(&s.key) {
                continue;
            }
            if s.parent.is_none_or(|p| added.contains(&p)) {
                ordered.push(s);
                added.insert(s.key);
            }
        }
        if ordered.len() == before {
            break;
        }
    }
    ordered
}

#[cfg(test)]
pub(crate) mod test_backend {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FakeWindow {
        pub parent: Option<NativeWindowId>,
        pub visible: bool,
        pub modal: bool,
        pub cleared_count: u32,
        pub focus_count: u32,
        pub bounds: Rect,
        pub presented_frames: Vec<(u32, u32, u32)>,
    }

    #[derive(Default, Debug)]
    pub struct FakeWindowBackend {
        next: u64,
        pub windows: BTreeMap<NativeWindowId, FakeWindow>,
        pub destroyed: Vec<NativeWindowId>,
    }

    impl NativeWindowBackend for FakeWindowBackend {
        fn create_window(
            &mut self,
            desc: &SurfaceWindowDescriptor,
            parent: Option<NativeWindowId>,
        ) -> Result<NativeWindowId, String> {
            self.next += 1;
            let id = NativeWindowId(self.next);
            self.windows.insert(
                id,
                FakeWindow {
                    parent,
                    visible: desc.visible,
                    modal: desc.modal,
                    cleared_count: 0,
                    focus_count: 0,
                    bounds: desc.bounds,
                    presented_frames: Vec::new(),
                },
            );
            Ok(id)
        }

        fn update_window(&mut self, handle: NativeWindowId, desc: &SurfaceWindowDescriptor) {
            if let Some(win) = self.windows.get_mut(&handle) {
                win.bounds = desc.bounds;
                win.modal = desc.modal;
            }
        }

        fn set_parent(&mut self, handle: NativeWindowId, parent: Option<NativeWindowId>) {
            if let Some(win) = self.windows.get_mut(&handle) {
                win.parent = parent;
            }
        }

        fn set_visible(&mut self, handle: NativeWindowId, visible: bool) {
            if let Some(win) = self.windows.get_mut(&handle) {
                win.visible = visible;
            }
        }

        fn focus_window(&mut self, handle: NativeWindowId) {
            if let Some(win) = self.windows.get_mut(&handle) {
                win.focus_count += 1;
            }
        }

        fn present_window_frame(
            &mut self,
            handle: NativeWindowId,
            frame: &DecodedWorkFrame,
            _view_size: ViewSize,
            _layout: Option<ViewLayout>,
        ) -> bool {
            let Some(win) = self.windows.get_mut(&handle) else {
                return false;
            };
            win.presented_frames
                .push((frame.width, frame.height, frame.frame_number));
            true
        }

        fn clear_window_frame(&mut self, handle: NativeWindowId) {
            if let Some(win) = self.windows.get_mut(&handle) {
                win.cleared_count += 1;
                win.presented_frames.clear();
            }
        }

        fn destroy_window(&mut self, handle: NativeWindowId) {
            if self.windows.remove(&handle).is_some() {
                self.destroyed.push(handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_backend::FakeWindowBackend;
    use super::*;
    use nightjar_policy::workstation::{
        AttachmentResponse, AttachmentResult, FrameStamp, PresentationId, Role, Scope, WorkOffer,
        windows::{Incarnation, WindowId},
    };

    fn key(window: u64, incarnation: u64) -> SurfaceKey {
        SurfaceKey::new(WindowId::new(window), Incarnation::new(incarnation))
    }

    fn attached_controller() -> (WindowController, FrameStamp) {
        let mut controller = WindowController::new();
        controller.negotiate(WorkOffer::Compatible);
        let scope = Scope {
            presentation: PresentationId::new(1),
            role: Role::Control,
        };
        let req = controller.begin_attach(scope).unwrap().request;
        controller
            .receive_attachment(AttachmentResponse {
                request: req.request,
                selection_revision: req.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation: 5,
                    isolation_verified: true,
                    scope,
                },
            })
            .unwrap();
        let stamp = FrameStamp {
            generation: 5,
            selection_revision: req.selection_revision,
            presentation: scope.presentation,
        };
        (controller, stamp)
    }

    #[test]
    fn reconciles_two_app_windows_modal_dialog_parenting_resize_close_and_mode_switch() {
        let (mut controller, stamp) = attached_controller();
        let mut manager = MultiWindowManager::new(FakeWindowBackend::default());
        manager.set_presentation_mode(PresentationMode::AppWindows);

        let monitor = Surface {
            key: key(1, 1),
            kind: SurfaceKind::Monitor,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
            scale_pct: 100,
        };
        let app_a = Surface {
            key: key(10, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 100,
                y: 100,
                width: 1280,
                height: 720,
            },
            scale_pct: 125,
        };
        let app_b = Surface {
            key: key(20, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 300,
                y: 200,
                width: 1024,
                height: 768,
            },
            scale_pct: 100,
        };
        let dialog = Surface {
            key: key(30, 1),
            kind: SurfaceKind::Dialog,
            parent: Some(app_a.key),
            modal: true,
            bounds: Rect {
                x: 400,
                y: 300,
                width: 480,
                height: 320,
            },
            scale_pct: 125,
        };

        // Pass dialog before its parent in input slice; manager must create parent first.
        let report = manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 1,
                    surfaces: vec![dialog, monitor, app_a, app_b],
                    focused: Some(app_a.key),
                },
            )
            .unwrap();
        assert_eq!(report.created.len(), 4);
        assert_eq!(manager.surface_count(), 4);

        // Modal dialog must be parented to app_a's native handle and receive routed focus!
        let app_a_handle = manager.handle_for(app_a.key).unwrap();
        let dialog_handle = manager.handle_for(dialog.key).unwrap();
        let fake_dialog = &manager.backend().windows[&dialog_handle];
        assert_eq!(fake_dialog.parent, Some(app_a_handle));
        assert!(fake_dialog.modal);
        assert_eq!(controller.focused(), Some(dialog.key));

        // In AppWindows mode, monitor is hidden and the two apps + dialog are visible.
        let visible = manager.visible_surfaces();
        assert_eq!(visible, vec![app_a.key, app_b.key, dialog.key]);

        // Present frames so actions & input work on app_b and dialog.
        for s_key in [monitor.key, app_a.key, app_b.key, dialog.key] {
            manager
                .accept_surface_frame(
                    &mut controller,
                    SurfaceFrame {
                        stamp,
                        snapshot_revision: 1,
                        surface: s_key,
                        revision: 1,
                    },
                )
                .unwrap();
        }

        // Resize & close on app_b forward cleanly through WindowController.
        let resize_id = manager
            .handle_resize(&mut controller, app_b.key, 1440, 900)
            .unwrap();
        assert_eq!(
            controller.dispatch(resize_id).unwrap(),
            nightjar_policy::workstation::windows::QueuedEvent::Action {
                surface: app_b.key,
                action: WindowAction::Resize {
                    width: 1440,
                    height: 900
                }
            }
        );
        let close_id = manager.handle_close(&mut controller, app_b.key).unwrap();
        assert_eq!(
            controller.dispatch(close_id).unwrap(),
            nightjar_policy::workstation::windows::QueuedEvent::Action {
                surface: app_b.key,
                action: WindowAction::Close,
            }
        );

        // Switching to Desktop mode shows monitor and hides app windows WITHOUT ending session.
        manager.set_presentation_mode(PresentationMode::Desktop);
        assert_eq!(manager.visible_surfaces(), vec![monitor.key]);
        assert_eq!(
            controller.session().phase(),
            nightjar_policy::workstation::Phase::Attached
        );

        // Switching back to AppWindows restores app windows cleanly.
        manager.set_presentation_mode(PresentationMode::AppWindows);
        assert_eq!(
            manager.visible_surfaces(),
            vec![app_a.key, app_b.key, dialog.key]
        );

        // Clear all frames marks every surface cleared and notifies backend.
        manager.clear_all_frames();
        assert!(manager.descriptor(app_a.key).unwrap().frame_cleared);
        assert_eq!(manager.backend().windows[&app_a_handle].cleared_count, 1);

        // H1: destroy_all MUST destroy child dialogs BEFORE their parent windows!
        manager.destroy_all();
        let destroyed = &manager.backend().destroyed;
        let dialog_pos = destroyed
            .iter()
            .position(|&h| h == dialog_handle)
            .expect("dialog destroyed");
        let parent_pos = destroyed
            .iter()
            .position(|&h| h == app_a_handle)
            .expect("parent destroyed");
        assert!(
            dialog_pos < parent_pos,
            "child dialog must be destroyed BEFORE its parent window (destroyed order: {destroyed:?})"
        );
    }

    #[test]
    fn reconcile_destroys_children_before_parents_and_clears_on_empty_inventory() {
        let (mut controller, stamp) = attached_controller();
        let mut manager = MultiWindowManager::new(FakeWindowBackend::default());
        manager.set_presentation_mode(PresentationMode::AppWindows);

        let parent = Surface {
            key: key(100, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            scale_pct: 100,
        };
        let child = Surface {
            key: key(10, 1), // Deliberately lower WindowId than parent!
            kind: SurfaceKind::Dialog,
            parent: Some(parent.key),
            modal: true,
            bounds: Rect {
                x: 200,
                y: 150,
                width: 400,
                height: 300,
            },
            scale_pct: 100,
        };
        manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 1,
                    surfaces: vec![child, parent],
                    focused: Some(parent.key),
                },
            )
            .unwrap();
        let parent_handle = manager.handle_for(parent.key).unwrap();
        let child_handle = manager.handle_for(child.key).unwrap();

        // Removing both in a snapshot update (empty inventory) clears surfaces AND destroys child first!
        let report = manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 2,
                    surfaces: Vec::new(),
                    focused: None,
                },
            )
            .unwrap();
        assert_eq!(manager.surface_count(), 0);
        assert_eq!(report.destroyed, vec![child.key, parent.key]);
        assert_eq!(
            manager.backend().destroyed,
            vec![child_handle, parent_handle]
        );
    }

    #[derive(Default)]
    struct FailingCreateBackend {
        inner: FakeWindowBackend,
        fail_surface: Option<SurfaceKey>,
    }

    impl NativeWindowBackend for FailingCreateBackend {
        fn create_window(
            &mut self,
            desc: &SurfaceWindowDescriptor,
            parent: Option<NativeWindowId>,
        ) -> Result<NativeWindowId, String> {
            if self.fail_surface == Some(desc.key) {
                return Err("mock window creation failure".into());
            }
            self.inner.create_window(desc, parent)
        }
        fn update_window(&mut self, handle: NativeWindowId, desc: &SurfaceWindowDescriptor) {
            self.inner.update_window(handle, desc);
        }
        fn set_parent(&mut self, handle: NativeWindowId, parent: Option<NativeWindowId>) {
            self.inner.set_parent(handle, parent);
        }
        fn set_visible(&mut self, handle: NativeWindowId, visible: bool) {
            self.inner.set_visible(handle, visible);
        }
        fn focus_window(&mut self, handle: NativeWindowId) {
            self.inner.focus_window(handle);
        }
        fn clear_window_frame(&mut self, handle: NativeWindowId) {
            self.inner.clear_window_frame(handle);
        }
        fn destroy_window(&mut self, handle: NativeWindowId) {
            self.inner.destroy_window(handle);
        }
    }

    #[test]
    fn failed_create_window_is_reported_and_never_focused_or_routed() {
        let (mut controller, stamp) = attached_controller();
        let failed = Surface {
            key: key(55, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            scale_pct: 100,
        };
        let mut manager = MultiWindowManager::new(FailingCreateBackend {
            fail_surface: Some(failed.key),
            ..Default::default()
        });
        manager.set_presentation_mode(PresentationMode::AppWindows);

        let report = manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 1,
                    surfaces: vec![failed],
                    focused: Some(failed.key),
                },
            )
            .unwrap();
        assert!(report.created.is_empty());
        assert_eq!(
            report.failed_creations,
            vec![(failed.key, "mock window creation failure".to_string())]
        );
        assert!(manager.handle_for(failed.key).is_none());
        assert!(manager.descriptor(failed.key).is_none());
        assert!(
            manager
                .backend()
                .inner
                .windows
                .values()
                .all(|w| w.focus_count == 0)
        );
    }

    #[test]
    fn remote_geom_update_preserves_locally_resized_view_size() {
        let (mut controller, stamp) = attached_controller();
        let mut manager = MultiWindowManager::new(FakeWindowBackend::default());
        manager.set_presentation_mode(PresentationMode::AppWindows);

        let initial = Surface {
            key: key(77, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            scale_pct: 100,
        };
        manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 1,
                    surfaces: vec![initial],
                    focused: Some(initial.key),
                },
            )
            .unwrap();

        let local_size = ViewSize {
            width: 900,
            height: 600,
        };
        manager.update_local_viewport(initial.key, local_size.width, local_size.height);

        let resized_remote = Surface {
            bounds: Rect {
                x: 10,
                y: 20,
                width: 1920,
                height: 1080,
            },
            ..initial
        };
        let report = manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 2,
                    surfaces: vec![resized_remote],
                    focused: Some(initial.key),
                },
            )
            .unwrap();
        assert_eq!(report.updated, vec![initial.key]);
        let desc = manager.descriptor(initial.key).unwrap();
        assert_eq!(desc.view_size, local_size);
        assert_eq!(desc.bounds, resized_remote.bounds);
        assert_eq!(desc.layout, resized_remote.fit_in(local_size).ok());
    }

    #[test]
    fn hidpi_bounds_and_update_window_resize_guards() {
        let base = Rect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        assert_eq!(logical_window_size(base, 2.0), (1280, 720));
        assert_eq!(logical_window_size(base, 1.0), (2560, 1440));
        assert_eq!(logical_window_size(base, 0.0), (2560, 1440));

        let mut desc = SurfaceWindowDescriptor {
            key: key(1, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: base,
            scale_pct: 100,
            view_size: ViewSize {
                width: 2560,
                height: 1440,
            },
            layout: None,
            visible: true,
            minimized: false,
            focused: false,
            presented_revision: None,
            frame_cleared: false,
            title: String::new(),
        };
        // Modal/scale_pct change with unchanged bounds must not resize.
        desc.modal = true;
        desc.scale_pct = 150;
        assert!(!should_resize_on_update(
            base,
            (1280, 720),
            &desc,
            Some((1280, 720)),
        ));

        // Ordinary remote bounds change where viewport still matches previous remote logical
        // (or previous physical bounds) resizes cleanly instead of comparing against new bounds!
        let grown = Rect {
            x: 0,
            y: 0,
            width: 3200,
            height: 1800,
        };
        desc.bounds = grown;
        // Case A: viewport still equals previous physical bounds (before SDL resize event).
        desc.view_size = ViewSize {
            width: 2560,
            height: 1440,
        };
        assert!(should_resize_on_update(
            base,
            (1280, 720),
            &desc,
            Some((1280, 720)),
        ));
        // Case B: viewport equals previous HiDPI logical size (after SDL resize event).
        desc.view_size = ViewSize {
            width: 1280,
            height: 720,
        };
        assert!(should_resize_on_update(
            base,
            (1280, 720),
            &desc,
            Some((1280, 720)),
        ));

        // Locally resized window keeps its user-chosen size even when remote bounds change.
        assert!(!should_resize_on_update(
            base,
            (1280, 720),
            &desc,
            Some((1100, 650)),
        ));
        desc.view_size = ViewSize {
            width: 900,
            height: 600,
        };
        assert!(!should_resize_on_update(
            base,
            (1280, 720),
            &desc,
            Some((1280, 720)),
        ));
    }

    #[test]
    fn reconcile_successive_snapshots_applies_remote_resize_and_preserves_local_resize() {
        /// Simulates `SdlWindowBackend`'s per-window `last_remote_bounds` + `last_remote_logical`
        /// + current SDL logical window size driven end-to-end by `MultiWindowManager`.
        struct TrackedWindow {
            last_bounds: Rect,
            last_logical: (i32, i32),
            cur_logical: (i32, i32),
            resizes: u32,
        }

        struct ResizeTrackingBackend {
            density: f32,
            next: u64,
            windows: BTreeMap<NativeWindowId, TrackedWindow>,
        }

        impl ResizeTrackingBackend {
            fn new(density: f32) -> Self {
                Self {
                    density,
                    next: 0,
                    windows: BTreeMap::new(),
                }
            }

            fn simulate_local_user_resize(&mut self, handle: NativeWindowId, w: i32, h: i32) {
                if let Some(entry) = self.windows.get_mut(&handle) {
                    entry.cur_logical = (w, h);
                }
            }

            fn logical_size(&self, handle: NativeWindowId) -> (i32, i32) {
                self.windows[&handle].cur_logical
            }

            fn resize_count(&self, handle: NativeWindowId) -> u32 {
                self.windows[&handle].resizes
            }
        }

        impl NativeWindowBackend for ResizeTrackingBackend {
            fn create_window(
                &mut self,
                desc: &SurfaceWindowDescriptor,
                _parent: Option<NativeWindowId>,
            ) -> Result<NativeWindowId, String> {
                self.next += 1;
                let id = NativeWindowId(self.next);
                let logical = logical_window_size(desc.bounds, self.density);
                self.windows.insert(
                    id,
                    TrackedWindow {
                        last_bounds: desc.bounds,
                        last_logical: logical,
                        cur_logical: logical,
                        resizes: 0,
                    },
                );
                Ok(id)
            }

            fn update_window(&mut self, handle: NativeWindowId, desc: &SurfaceWindowDescriptor) {
                if let Some(win) = self.windows.get_mut(&handle) {
                    if should_resize_on_update(
                        win.last_bounds,
                        win.last_logical,
                        desc,
                        Some(win.cur_logical),
                    ) {
                        let next_logical = logical_window_size(desc.bounds, self.density);
                        win.cur_logical = next_logical;
                        win.last_logical = next_logical;
                        win.resizes += 1;
                    }
                    win.last_bounds = desc.bounds;
                }
            }

            fn set_parent(&mut self, _handle: NativeWindowId, _parent: Option<NativeWindowId>) {}
            fn set_visible(&mut self, _handle: NativeWindowId, _visible: bool) {}
            fn focus_window(&mut self, _handle: NativeWindowId) {}
            fn clear_window_frame(&mut self, _handle: NativeWindowId) {}
            fn destroy_window(&mut self, handle: NativeWindowId) {
                self.windows.remove(&handle);
            }
        }

        let (mut controller, stamp) = attached_controller();
        let mut manager = MultiWindowManager::new(ResizeTrackingBackend::new(2.0));
        manager.set_presentation_mode(PresentationMode::AppWindows);

        // Snapshot 1: initial 2560x1440 surface on 2x HiDPI -> logical (1280, 720).
        let s1 = Surface {
            key: key(88, 1),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
            scale_pct: 200,
        };
        manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 1,
                    surfaces: vec![s1],
                    focused: Some(s1.key),
                },
            )
            .unwrap();
        let handle = manager.handle_for(s1.key).unwrap();
        assert_eq!(manager.backend().logical_size(handle), (1280, 720));
        // SDL delivers the initial logical window size back into `update_local_viewport`.
        manager.update_local_viewport(s1.key, 1280, 720);

        // Snapshot 2: ordinary remote resize to 3200x1800 -> MUST recognize as remote and resize to (1600, 900)!
        let s2 = Surface {
            bounds: Rect {
                x: 0,
                y: 0,
                width: 3200,
                height: 1800,
            },
            ..s1
        };
        manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 2,
                    surfaces: vec![s2],
                    focused: Some(s1.key),
                },
            )
            .unwrap();
        assert_eq!(
            manager.backend().logical_size(handle),
            (1600, 900),
            "ordinary remote resize must update native window logical size"
        );
        assert_eq!(manager.backend().resize_count(handle), 1);
        manager.update_local_viewport(s1.key, 1600, 900);

        // User locally resizes window to (1024, 640).
        manager
            .backend_mut()
            .simulate_local_user_resize(handle, 1024, 640);
        manager.update_local_viewport(s1.key, 1024, 640);

        // Snapshot 3: unchanged remote bounds (only scale_pct change) -> MUST preserve local resize!
        let s3 = Surface {
            scale_pct: 175,
            ..s2
        };
        manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 3,
                    surfaces: vec![s3],
                    focused: Some(s1.key),
                },
            )
            .unwrap();
        assert_eq!(manager.backend().logical_size(handle), (1024, 640));
        assert_eq!(manager.backend().resize_count(handle), 1);
        assert_eq!(
            manager.descriptor(s1.key).unwrap().view_size,
            ViewSize {
                width: 1024,
                height: 640
            }
        );

        // Snapshot 4: subsequent remote bounds change -> STILL preserves genuine local user resize!
        let s4 = Surface {
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            ..s3
        };
        manager
            .reconcile_snapshot(
                &mut controller,
                SurfaceSnapshot {
                    stamp,
                    revision: 4,
                    surfaces: vec![s4],
                    focused: Some(s1.key),
                },
            )
            .unwrap();
        assert_eq!(manager.backend().logical_size(handle), (1024, 640));
        assert_eq!(manager.backend().resize_count(handle), 1);
        assert_eq!(
            manager.descriptor(s1.key).unwrap().view_size,
            ViewSize {
                width: 1024,
                height: 640
            }
        );
    }
}
