//! AMD Direct Capture (`capture = amd`): AMF's display capture component
//! (`AMFDisplayCapture`) reads the Radeon driver's own presented surface, the
//! one AMD Fluid Motion Frames writes its generated frames into, where WGC and
//! Desktop Duplication take the desktop Windows composes.
//!
//! The capture mode, frame rate and Radeon-only setup follow Foundation
//! Sunshine's AMD Direct Capture (src/platform/windows/display_amd.cpp, its
//! AFMF capture fixes in commits 02d41dc "fix AFMF capture with AMD capture"
//! (#151, 2025-07-25) and 804ad30 (#175, 2025-08-04), released in
//! v2025.801.111024 and v2025.810), Copyright (c) Foundation Sunshine
//! authors, GPL-3.0: `WAIT_FOR_PRESENT` instead of `GET_CURRENT_SURFACE`,
//! the stream's frame rate instead of 0, and a duplicated output surface.
use super::{Device, GpuImage, GpuPool, Image};
use crate::{amf::check, text::static_wide};
use anyhow::{Context, Result, bail};
use butterpollo_win_abi::amf::*;
use std::{ptr, time::Instant};
use windows::{
    Win32::Graphics::{Direct3D11::*, Dxgi::Common::*},
    core::Interface,
};

/// AMD Direct Capture needs AMF 1.4.30 or newer (Foundation Sunshine's floor).
const MINIMUM_VERSION: u64 = (1 << 48) | (4 << 32) | (30 << 16);
/// AMD's PCI vendor ID.
const AMD: u32 = 0x1002;

/// Returned when AMD Direct Capture delivers a surface format that cannot be safely
/// classified for encoding (e.g. 10-bit SDR `R10G10B10A2_UNORM` on a non-HDR display),
/// signalling the capture worker to fall back to Windows Graphics Capture instead of
/// reopening AMD Direct Capture in a loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedSurfaceFormat(pub String);

impl std::fmt::Display for UnsupportedSurfaceFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UnsupportedSurfaceFormat {}

/// When the driver presented a captured picture, from the surface's properties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Presented {
    /// `FrameIndex`: pictures the display presented since capture started.
    pub index: i64,
    // `FlipTimesamp` is deliberately not read: the in-tree DisplayCapture.h
    // documents it only as the "flip timestmap of presented frame", with no
    // epoch or unit, and the captured time stays `Instant::now()` at the copy.
}

pub struct Session {
    pub gpu: Device,
    _library: libloading::Library,
    context: *mut AMFContext,
    component: *mut AMFComponent,
    /// The picture last copied, kept until the next so AMF does not reuse it
    /// while the copy may still read it.
    held: *mut AMFSurface,
    /// D3D12 compute fence for the copy reading `held`, waited on before
    /// releasing `held` so AMF cannot overwrite the surface mid-read.
    held_ready: Option<crate::compute::Ready>,
    pub(crate) owned: GpuPool,
    staging: Option<ID3D11Texture2D>,
    /// The last picture's present index.
    pub last: Option<Presented>,
    /// Presents the capture skipped (`FrameIndex` gaps).
    pub skipped: u64,
    /// Last observed D3D11 surface format, so colour metadata refreshes on format transitions
    /// instead of locking the watcher cache on every steady-state frame.
    last_format: Option<DXGI_FORMAT>,
}
// SAFETY: The AMF objects are used only through `&mut self` on the capture thread; the D3D11
// device is multithread-protected (`Device::create`).
unsafe impl Send for Session {}

fn int(value: i64) -> AMFVariantStruct {
    crate::amf::int(value)
}
fn set(component: *mut AMFComponent, name: &'static str, value: AMFVariantStruct) -> Result<()> {
    // SAFETY: `component` is live, `name` NUL-terminated, and AMF copies the variant.
    unsafe {
        check(((*(*component).pVtbl).SetProperty.unwrap())(
            component,
            static_wide(name).as_ptr(),
            value,
        ))
        .with_context(|| format!("AMD Direct Capture {name}"))
    }
}
/// An int64 property of `surface`, if it has one.
///
/// # Safety
///
/// `surface` is a live AMF surface.
unsafe fn surface_int(surface: *mut AMFSurface, name: &'static str) -> Option<i64> {
    let mut value = int(0);
    // SAFETY: The caller passes a live surface; `value` is initialized and only an INT64
    // result is read.
    unsafe {
        let result = ((*(*surface).pVtbl).GetProperty.unwrap())(
            surface,
            static_wide(name).as_ptr(),
            &mut value,
        );
        // The union is read only when GetProperty succeeded with an INT64 value.
        if result == AMF_RESULT_AMF_OK && value.type_ == AMF_VARIANT_TYPE_AMF_VARIANT_INT64 {
            Some(value.__bindgen_anon_1.int64Value)
        } else {
            None
        }
    }
}

/// The highest `FrameRate` AMF takes: AMF 1.5.3 declares (0,1)..(200,1), whole frames per
/// second, so a rate in millihertz (refresh x 1000 over 1000) failed AMF_OUT_OF_RANGE.
const MAX_FRAME_RATE: u32 = 200;

/// `FrameRate` for a display refreshing at `refresh_hz` (0 when unknown, taken as 60): whole
/// hertz over 1, within 1-[`MAX_FRAME_RATE`]; true when a faster display was clamped.
fn frame_rate(refresh_hz: u32) -> (u32, bool) {
    let hz = if refresh_hz == 0 { 60 } else { refresh_hz };
    (hz.clamp(1, MAX_FRAME_RATE), hz > MAX_FRAME_RATE)
}

/// Whether `next_gpu` should refresh DXGI colour state synchronously before validating
/// `format`: on surface-format transitions (including the first frame) and before rejecting
/// a non-HDR `R10G10B10A2_UNORM` surface. Steady-state frames use the lock-free published state.
fn should_refresh_color(
    format: DXGI_FORMAT,
    last_format: Option<DXGI_FORMAT>,
    in_hdr: Option<bool>,
) -> bool {
    last_format != Some(format) || (format == DXGI_FORMAT_R10G10B10A2_UNORM && in_hdr != Some(true))
}

/// Guards against misclassifying a 10-bit SDR (`R10G10B10A2_UNORM` gamma-2.2) swapchain as
/// `Pixel::Rgba10Pq` (BT.2020 ST.2084 PQ), mirroring Desktop Duplication's HDR guard.
fn validate_surface_format(format: DXGI_FORMAT, in_hdr: Option<bool>) -> Result<()> {
    if format == DXGI_FORMAT_R10G10B10A2_UNORM && in_hdr != Some(true) {
        return Err(anyhow::Error::new(UnsupportedSurfaceFormat(
            "AMD Direct Capture returned 10-bit R10G10B10A2_UNORM on a non-HDR display, which cannot be encoded as HDR10 PQ".into(),
        )));
    }
    Ok(())
}

/// What the stream's warning tells the user when AMD Direct Capture could not start with
/// `error` and WGC captures instead: a driver update only when the driver is too old.
pub(super) fn fallback_advice(error: &str) -> &'static str {
    if error.contains("needs AMF") {
        "The Radeon driver is too old for it; update the Radeon driver or choose another capture method."
    } else if error.contains("another vendor's GPU") {
        "The display is not on a Radeon; choose another capture method."
    } else if error.contains("AMF error") {
        "The Radeon driver refused the capture settings; choose another capture method."
    } else {
        "Choose another capture method."
    }
}

struct DataGuard(*mut AMFData);

impl Drop for DataGuard {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: `self.0` is an owned interface from `QueryOutput`; check `pVtbl` and `Release`
        // so an incomplete driver vtable never panics or dereferences null on error cleanup.
        unsafe {
            let vtbl = (*self.0).pVtbl;
            if !vtbl.is_null()
                && let Some(release) = (*vtbl).Release
            {
                release(self.0);
            }
        }
    }
}

struct SurfaceGuard(*mut AMFSurface);

impl SurfaceGuard {
    fn take(&mut self) -> *mut AMFSurface {
        std::mem::replace(&mut self.0, ptr::null_mut())
    }
}

impl Drop for SurfaceGuard {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: `self.0` is an owned surface from `QueryInterface` not yet transferred to
        // `Session::held`; check `pVtbl` and `Release` before calling.
        unsafe {
            let vtbl = (*self.0).pVtbl;
            if !vtbl.is_null()
                && let Some(release) = (*vtbl).Release
            {
                release(self.0);
            }
        }
    }
}

/// Validate `data`, query its [`AMFSurface`] interface, release `data`, and validate the surface;
/// releases any owned interface with a `Release` slot if validation or `QueryInterface` fails.
///
/// # Safety
/// `data` must be a non-null owned [`AMFData`] pointer from `QueryOutput`.
unsafe fn acquire_validated_surface(data: *mut AMFData) -> Result<SurfaceGuard> {
    let mut queried = ptr::null_mut();
    let data_guard = DataGuard(data);
    // Checked acquisition: a driver without these data slots
    // fails the capture here instead of panicking mid-stream.
    // SAFETY: caller guarantees `data` is a live `AMFData` interface.
    unsafe {
        crate::amf::validate_data(data_guard.0, "AMD Direct Capture output")?;
    }
    // SAFETY: `validate_data` verified `pVtbl` and `QueryInterface`.
    let result = unsafe {
        ((*(*data_guard.0).pVtbl).QueryInterface.unwrap())(
            data_guard.0,
            &crate::amf::focus::SURFACE_IID,
            &mut queried,
        )
    };
    drop(data_guard);
    check(result).context("AMD Direct Capture output is not a surface")?;
    if queried.is_null() {
        bail!("AMD Direct Capture returned no surface");
    }
    let surface_guard = SurfaceGuard(queried.cast());
    // SAFETY: `queried` was returned by `QueryInterface` for `SURFACE_IID`.
    unsafe {
        crate::amf::validate_surface(surface_guard.0, "AMD Direct Capture surface")?;
    }
    Ok(surface_guard)
}

impl Session {
    /// Capture display `name` on its own GPU, at most at its refresh rate.
    pub fn new(name: &str) -> Result<Self> {
        let gpu = Device::for_display(name, "", "")?;
        // Foundation Sunshine sets the stream's rate; a display's refresh
        // bounds every rate it can present, generated frames included.
        let refresh_hz = super::current_refresh_hz(&gpu.display.display_name);
        let (fps, clamped) = frame_rate(refresh_hz);
        if clamped {
            tracing::info!(
                refresh_hz,
                fps,
                "AMD Direct Capture runs at its highest rate, below the display's refresh"
            );
        }
        if gpu.vendor != AMD {
            bail!(
                "AMD Direct Capture needs the display on a Radeon; {} is on another vendor's GPU",
                gpu.display.friendly_name
            );
        }
        // SAFETY: The runtime exports AMFQueryVersion and AMFInit with the SDK's C ABI; the
        // factory, context and component are owned interfaces released in Drop (or below on
        // error), and the library outlives them.
        unsafe {
            let library = crate::telemetry::system_library("amfrt64.dll")
                .context("AMD AMF runtime unavailable")?;
            let query: libloading::Symbol<unsafe extern "C" fn(*mut u64) -> AMF_RESULT> =
                library.get(b"AMFQueryVersion\0")?;
            let mut runtime = 0u64;
            check(query(&mut runtime)).context("AMFQueryVersion")?;
            if runtime < MINIMUM_VERSION {
                bail!(
                    "AMD Direct Capture needs AMF 1.4.30 or newer; the driver has {}. Update the Radeon driver",
                    butterpollo_media_policy::codec_support::amf_version_text(runtime)
                );
            }
            let init: libloading::Symbol<
                unsafe extern "C" fn(u64, *mut *mut AMFFactory) -> AMF_RESULT,
            > = library.get(b"AMFInit\0")?;
            let mut factory = ptr::null_mut();
            // The runtime's own version, so an older driver accepts it.
            check(init(runtime.min(header_version()), &mut factory)).context("AMFInit")?;
            if factory.is_null() {
                bail!("AMF returned no factory");
            }
            crate::amf::validate_factory(factory)?;
            let mut context = ptr::null_mut();
            check(((*(*factory).pVtbl).CreateContext.unwrap())(
                factory,
                &mut context,
            ))?;
            let mut session = Self {
                gpu,
                _library: library,
                context,
                component: ptr::null_mut(),
                held: ptr::null_mut(),
                held_ready: None,
                owned: GpuPool::default(),
                staging: None,
                last: None,
                skipped: 0,
                last_format: None,
            };
            crate::amf::validate_context(context)?;
            check(((*(*context).pVtbl).InitDX11.unwrap())(
                context,
                session.gpu.device.as_raw(),
                AMF_DX_VERSION_AMF_DX11_1,
            ))
            .context("AMF InitDX11")?;
            check(((*(*factory).pVtbl).CreateComponent.unwrap())(
                factory,
                context,
                static_wide("AMFDisplayCapture").as_ptr(),
                &mut session.component,
            ))
            .context("AMF CreateComponent AMFDisplayCapture")?;
            if session.component.is_null() {
                bail!("AMF returned no display capture");
            }
            crate::amf::validate_component(session.component, "AMD Direct Capture")?;
            let c = session.component;
            set(
                c,
                "MonitorIndex",
                int(i64::from(session.gpu.display.output_index)),
            )?;
            set(
                c,
                "FrameRate",
                AMFVariantStruct {
                    type_: AMF_VARIANT_TYPE_AMF_VARIANT_RATE,
                    __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 {
                        rateValue: AMFRate { num: fps, den: 1 },
                    },
                },
            )?;
            set(
                c,
                "CaptureMode",
                int(AMF_DISPLAYCAPTURE_MODE_ENUM_AMF_DISPLAYCAPTURE_MODE_WAIT_FOR_PRESENT as i64),
            )?;
            set(c, "DuplicateOutput", crate::amf::gpu::boolean(true))?;
            // WGC and the display driver show the pointer; so does this.
            set(c, "EmbedCursor", crate::amf::gpu::boolean(true))?;
            check(((*(*c).pVtbl).Init.unwrap())(
                c,
                AMF_SURFACE_FORMAT_AMF_SURFACE_UNKNOWN,
                0,
                0,
            ))
            .context("AMD Direct Capture Init")?;
            tracing::info!(
                display = %session.gpu.display.friendly_name,
                output = session.gpu.display.output_index,
                runtime = butterpollo_media_policy::codec_support::amf_version_text(runtime),
                fps,
                "AMD Direct Capture started (waits for each present)"
            );
            Ok(session)
        }
    }
    fn release_held(&mut self) {
        if let Some(ready) = self.held_ready.take()
            && let Err(error) = ready.wait()
        {
            tracing::warn!(%error, "waiting for AMD Direct Capture compute copy failed before releasing surface");
        }
        if !self.held.is_null() {
            // SAFETY: `held` is the one reference this session took in `next_gpu`.
            unsafe {
                ((*(*self.held).pVtbl).Release.unwrap())(self.held);
            }
            self.held = ptr::null_mut();
        }
    }
    /// The newest presented picture, copied into a texture the stream owns,
    /// or `None` when nothing was presented since the last call.
    pub fn next_gpu(&mut self, origin: u64) -> Result<Option<std::sync::Arc<GpuImage>>> {
        // Backpressure (a full pool, or AMF with nothing new to hand over
        // below) must not hide a removed device while consumers still own
        // its snapshots: probe before either early return, as Desktop
        // Duplication does under backpressure.
        if let Some(loss) = crate::device_loss::DeviceLost::d3d11(&self.gpu.device) {
            return Err(loss.into());
        }
        if !self.owned.has_capacity() {
            return Ok(None);
        }
        // SAFETY: `component` is live; QueryOutput hands an owned reference, queried for its
        // surface interface and released once; the surface's plane texture is borrowed while
        // the surface is held.
        unsafe {
            let mut data = ptr::null_mut();
            let result =
                ((*(*self.component).pVtbl).QueryOutput.unwrap())(self.component, &mut data);
            if data.is_null() {
                if matches!(result, AMF_RESULT_AMF_OK | AMF_RESULT_AMF_REPEAT) {
                    return Ok(None);
                }
                check(result).context("AMD Direct Capture QueryOutput")?;
                return Ok(None);
            }
            let mut surface_guard = acquire_validated_surface(data)?;
            let surface = surface_guard.0;
            let detected = Instant::now();
            let presented = Presented {
                index: surface_int(surface, "FrameIndex").unwrap_or(0),
            };
            if let Some(last) = self.last
                && presented.index > last.index + 1
            {
                self.skipped += (presented.index - last.index - 1) as u64;
            }
            self.last = Some(presented);
            // The previous picture's copy was queued before this one.
            self.release_held();
            self.held = surface_guard.take();
            let plane = ((*(*surface).pVtbl).GetPlaneAt.unwrap())(surface, 0);
            if plane.is_null() {
                bail!("AMD Direct Capture surface has no plane");
            }
            crate::amf::validate_plane(plane, "AMD Direct Capture plane")?;
            let raw = ((*(*plane).pVtbl).GetNative.unwrap())(plane);
            let texture = ID3D11Texture2D::from_raw_borrowed(&raw)
                .context("AMD Direct Capture surface has no D3D11 texture")?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.ArraySize != 1 {
                bail!(
                    "AMD Direct Capture returned a texture array ({} slices), which the stream cannot read",
                    desc.ArraySize
                );
            }
            if should_refresh_color(desc.Format, self.last_format, self.gpu.display_in_hdr()) {
                self.gpu.refresh_color();
            }
            self.last_format = Some(desc.Format);
            validate_surface_format(desc.Format, self.gpu.display_in_hdr())?;
            let image = self.owned.copy(&self.gpu, texture, None)?;
            if self.owned.compute.is_some()
                && let Some(ref img) = image
            {
                self.held_ready = img.ready.clone();
            }
            Ok(image.map(|mut image| {
                image.captured = Instant::now();
                image.detected = detected;
                image.published = Instant::now();
                image.origin = origin;
                std::sync::Arc::new(image)
            }))
        }
    }
    /// The newest presented picture in CPU memory.
    pub fn next_frame(&mut self) -> Result<Option<Image>> {
        self.next_gpu(0)?
            .map(|image| image.readback(&mut self.staging))
            .transpose()
    }
}
/// This build's AMF header version.
fn header_version() -> u64 {
    ((AMF_VERSION_MAJOR as u64) << 48)
        | ((AMF_VERSION_MINOR as u64) << 32)
        | ((AMF_VERSION_RELEASE as u64) << 16)
        | AMF_VERSION_BUILD_NUM as u64
}
impl Drop for Session {
    fn drop(&mut self) {
        // Drain any in-flight D3D12 compute copy reading AMF's surface before
        // releasing the surface and terminating the AMF capture component.
        self.owned.compute = None;
        self.release_held();
        if let Some(last) = self.last {
            tracing::info!(
                presents = last.index,
                missed = self.skipped,
                "AMD Direct Capture stopped"
            );
        }
        // SAFETY: Self owns the component and context references; the component terminates
        // before the context, and the library outlives both.
        unsafe {
            // A component that failed open-time vtable validation may lack
            // these slots; leaking it beats panicking in Drop.
            if !self.component.is_null() && !(*self.component).pVtbl.is_null() {
                let vtable = &*(*self.component).pVtbl;
                if let Some(terminate) = vtable.Terminate {
                    terminate(self.component);
                }
                if let Some(release) = vtable.Release {
                    release(self.component);
                }
            }
            if !self.context.is_null() && !(*self.context).pVtbl.is_null() {
                let vtable = &*(*self.context).pVtbl;
                if let Some(terminate) = vtable.Terminate {
                    terminate(self.context);
                }
                if let Some(release) = vtable.Release {
                    release(self.context);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_minimum_runtime_is_amf_1_4_30() {
        assert_eq!(
            butterpollo_media_policy::codec_support::amf_version_text(MINIMUM_VERSION),
            "1.4.30.0"
        );
        assert!(header_version() > MINIMUM_VERSION);
    }

    #[test]
    fn the_frame_rate_is_whole_hertz_within_amfs_range() {
        assert_eq!(frame_rate(0), (60, false));
        assert_eq!(frame_rate(144), (144, false));
        assert_eq!(frame_rate(200), (200, false));
        assert_eq!(frame_rate(240), (200, true), "clamped, and logged");
    }

    #[test]
    fn the_fallback_names_the_real_reason() {
        let refused = "AMD Direct Capture FrameRate: AMF error AMF_OUT_OF_RANGE (5)";
        assert!(fallback_advice(refused).contains("refused the capture settings"));
        assert!(!fallback_advice(refused).contains("update"));
        let old = "AMD Direct Capture needs AMF 1.4.30 or newer; the driver has 1.4.29.0. Update the Radeon driver";
        assert!(fallback_advice(old).contains("update the Radeon driver"));
        let other =
            "AMD Direct Capture needs the display on a Radeon; DELL is on another vendor's GPU";
        assert!(fallback_advice(other).contains("not on a Radeon"));
    }

    #[test]
    fn non_hdr_10bit_surface_is_rejected_instead_of_tagged_pq() {
        assert!(validate_surface_format(DXGI_FORMAT_R10G10B10A2_UNORM, Some(true)).is_ok());
        for in_hdr in [Some(false), None] {
            let err = validate_surface_format(DXGI_FORMAT_R10G10B10A2_UNORM, in_hdr)
                .expect_err("non-HDR 10-bit surface must be rejected");
            assert!(
                err.downcast_ref::<UnsupportedSurfaceFormat>().is_some(),
                "error must carry UnsupportedSurfaceFormat for WGC fallback"
            );
        }
        for in_hdr in [Some(true), Some(false), None] {
            assert!(validate_surface_format(DXGI_FORMAT_B8G8R8A8_UNORM, in_hdr).is_ok());
            assert!(validate_surface_format(DXGI_FORMAT_R16G16B16A16_FLOAT, in_hdr).is_ok());
        }
    }

    #[test]
    fn color_refresh_runs_on_format_transition_not_steady_state() {
        // First frame and format transitions refresh synchronously.
        assert!(should_refresh_color(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            None,
            Some(true)
        ));
        assert!(should_refresh_color(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            Some(DXGI_FORMAT_B8G8R8A8_UNORM),
            Some(false)
        ));
        // Steady-state FP16 / HDR R10 frames skip synchronous DXGI locking.
        assert!(!should_refresh_color(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
            Some(false)
        ));
        assert!(!should_refresh_color(
            DXGI_FORMAT_R10G10B10A2_UNORM,
            Some(DXGI_FORMAT_R10G10B10A2_UNORM),
            Some(true)
        ));
        // Non-HDR R10 always refreshes once before rejecting.
        assert!(should_refresh_color(
            DXGI_FORMAT_R10G10B10A2_UNORM,
            Some(DXGI_FORMAT_R10G10B10A2_UNORM),
            Some(false)
        ));
    }

    #[test]
    fn the_capture_mode_waits_for_each_present() {
        assert_eq!(
            AMF_DISPLAYCAPTURE_MODE_ENUM_AMF_DISPLAYCAPTURE_MODE_WAIT_FOR_PRESENT,
            1
        );
    }

    #[test]
    fn session_does_not_cache_strong_d3d11_surface_refs() {
        let prod = include_str!("amd_direct.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production source before tests");
        assert!(!prod.contains("DESC_CACHE"));
        assert!(!prod.contains("descs:"));
        assert!(!prod.contains("ID3D11Texture2D, D3D11_TEXTURE2D_DESC"));
    }

    #[test]
    fn acquire_validated_surface_releases_surface_when_validation_fails() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static DATA_RELEASED: AtomicUsize = AtomicUsize::new(0);
        static SURFACE_RELEASED: AtomicUsize = AtomicUsize::new(0);
        static SURFACE_PTR: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn data_release(_: *mut AMFData) -> amf_long {
            DATA_RELEASED.fetch_add(1, Ordering::Relaxed);
            0
        }
        unsafe extern "C" fn data_pts(_: *mut AMFData) -> amf_pts {
            0
        }
        unsafe extern "C" fn data_qi(
            _: *mut AMFData,
            _: *const AMFGuid,
            out: *mut *mut std::ffi::c_void,
        ) -> AMF_RESULT {
            // SAFETY: caller provides valid out-pointer; `SURFACE_PTR` holds a live mock surface.
            unsafe { *out = SURFACE_PTR.load(Ordering::Relaxed) as *mut std::ffi::c_void };
            AMF_RESULT_AMF_OK
        }
        unsafe extern "C" fn surface_release(_: *mut AMFSurface) -> amf_long {
            SURFACE_RELEASED.fetch_add(1, Ordering::Relaxed);
            0
        }

        DATA_RELEASED.store(0, Ordering::Relaxed);
        SURFACE_RELEASED.store(0, Ordering::Relaxed);

        // SAFETY: zeroed vtables leave omitted slots as `None`.
        let mut surface_vtbl: AMFSurfaceVtbl = unsafe { std::mem::zeroed() };
        surface_vtbl.Release = Some(surface_release);
        // Leave `Convert` / `Acquire` / etc. as `None` so `validate_surface` fails.
        let mut surface = AMFSurface {
            pVtbl: &surface_vtbl,
        };
        SURFACE_PTR.store((&raw mut surface) as usize, Ordering::Relaxed);

        // SAFETY: zeroed vtable leaves omitted slots as `None`.
        let mut data_vtbl: AMFDataVtbl = unsafe { std::mem::zeroed() };
        data_vtbl.QueryInterface = Some(data_qi);
        data_vtbl.Release = Some(data_release);
        data_vtbl.GetPts = Some(data_pts);
        let mut data = AMFData { pVtbl: &data_vtbl };

        // SAFETY: `data` and `surface` point to live stack mocks for this call.
        let err = unsafe { acquire_validated_surface(&raw mut data) }
            .err()
            .expect("incomplete surface vtable must fail validation");
        assert!(err.to_string().contains("surface"), "{err:#}");
        assert_eq!(DATA_RELEASED.load(Ordering::Relaxed), 1);
        assert_eq!(SURFACE_RELEASED.load(Ordering::Relaxed), 1);
        SURFACE_PTR.store(0, Ordering::Relaxed);
    }
}
