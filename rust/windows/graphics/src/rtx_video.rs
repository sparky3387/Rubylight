//! RTX Video enhancement through the NVIDIA component's NGX adapter: NVIDIA's
//! video super resolution (VSR) running at 50-100% processing scale, which
//! sharpens and deblocks the picture before encoding. At 100% scale, SDR
//! pictures go directly to the model; scaled SDR (<100%) and native FP16 HDR
//! pictures (50-100%) run through a 4-tap bilinear proxy and matched-sample
//! residual resolve (`shaders/rtx_video.hlsl`, ported from Foundation
//! Sunshine's `hdr_filter.cpp`, GPL-3.0). Creation, enhancement and teardown
//! stay on one thread.
use crate::capture::{Device, GpuImage, GpuPool, Pixel};
use crate::nvidia_enhance::describe;
use anyhow::{Context, Result, bail};
use butterpollo_media_policy::nvidia_enhance::{
    RTX_VIDEO_SCALE_DEFAULT, normalize_rtx_video_scale, scaled_dimension,
};
use std::{ffi::c_void, ptr};
use windows::{
    Win32::Graphics::{
        Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Direct3D11::*, Dxgi::Common::*,
    },
    core::Interface,
};

type Create = unsafe extern "C" fn(*mut c_void, *mut u32) -> *mut c_void;
type Convert = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut u32) -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);

/// Try to create a shared D3D11->D3D12 fence signal for `device` so enhanced
/// textures can stay `SHARED_NTHANDLE | SHARED` on the D3D12 compute queue.
fn d3d11_signal(device: &Device) -> Option<crate::compute::D3d11Signal> {
    crate::compute::Compute::for_device(&device.device)
        .and_then(|compute| crate::compute::D3d11Signal::new(compute, device))
        .ok()
}

pub struct Filter {
    state: *mut c_void,
    convert: Convert,
    destroy: Destroy,
    device: Device,
    lock: ID3D11Multithread,
    quality: u32,
    scale_percent: u32,
    pool: GpuPool,
    proxy: Option<ProxyPasses>,
    _dll: libloading::Library,
}
impl Filter {
    /// An enhancer on the capture's device at VSR quality level `quality`
    /// (`butterpollo_media_policy::nvidia_enhance::rtx_video_quality`) and
    /// 100% processing scale.
    pub fn new_gpu(image: &GpuImage, quality: u32) -> Result<Self> {
        Self::new_gpu_with_scale(image, quality, RTX_VIDEO_SCALE_DEFAULT)
    }
    /// An enhancer on the capture's device at VSR quality level `quality` and
    /// processing scale `scale_percent` (50 to 100 in 5% steps).
    pub fn new_gpu_with_scale(image: &GpuImage, quality: u32, scale_percent: u32) -> Result<Self> {
        let device = image.gpu.clone();
        if device.vendor != 0x10de {
            bail!("RTX Video enhancement needs an NVIDIA GPU");
        }
        let lock: ID3D11Multithread = device.context.cast()?;
        let dll = crate::nvidia_enhance::load()?;
        // SAFETY: The adapter's ABI 3 (checked by `load`) exports these symbols with these types,
        // and Filter keeps `dll` and `device` while the pointers are used.
        unsafe {
            let create = *dll.get::<Create>(b"butterpollo_vsr_create\0")?;
            let convert = *dll.get::<Convert>(b"butterpollo_vsr_convert\0")?;
            let destroy = *dll.get::<Destroy>(b"butterpollo_vsr_destroy\0")?;
            let mut error = 0;
            let state = create(device.device.as_raw(), &mut error);
            if state.is_null() {
                bail!("RTX Video enhancement could not start: {}", describe(error));
            }
            let signal = d3d11_signal(&device);
            let pool = if signal.is_some() {
                GpuPool::shared_rtv(signal)
            } else {
                GpuPool::default()
            };
            Ok(Self {
                state,
                convert,
                destroy,
                device,
                lock,
                quality: quality.clamp(1, 4),
                scale_percent: normalize_rtx_video_scale(i64::from(scale_percent)),
                pool,
                proxy: None,
                _dll: dll,
            })
        }
    }
    pub fn set_quality(&mut self, quality: u32) {
        self.quality = quality.clamp(1, 4);
    }
    /// The VSR quality level this filter uses.
    pub fn quality(&self) -> u32 {
        self.quality
    }
    pub fn set_scale_percent(&mut self, scale_percent: u32) {
        self.scale_percent = normalize_rtx_video_scale(i64::from(scale_percent));
    }
    /// The processing scale percentage (50..=100 in 5% steps) this filter uses.
    pub fn scale_percent(&self) -> u32 {
        self.scale_percent
    }
    /// The enhanced picture, in the capture's format. SDR output is copied into
    /// a bounded shared pool; HDR output resolves directly into a pooled shared
    /// render-target texture when D3D11->D3D12 fence signalling is available.
    pub fn apply_gpu(&mut self, image: &GpuImage) -> Result<GpuImage> {
        if image.gpu.device.as_raw() != self.device.device.as_raw() {
            bail!("RTX Video enhancement needs a picture on the capture's GPU");
        }
        if !matches!(image.pixel, Pixel::Bgra8 | Pixel::RgbaF16) {
            bail!("RTX Video enhancement reads 8-bit SDR and FP16 HDR pictures only");
        }
        // Order D3D11 work after any external producer fence on the GPU without
        // stalling the stream thread on the CPU.
        image.order_d3d11()?;
        // SAFETY: `state` is the live NGX state on this device and `image` a live picture on it.
        // The adapter takes its own lock and then the device's multithread lock (ABI 3), so VSR
        // runs with neither held here; this filter's own passes, pool work and fence signal hold
        // the cached device multithread lock. NGX's output is only borrowed while it is read.
        unsafe { self.enhance(image) }
    }
    /// Copy `texture` into `self.pool`, falling back once to a non-shared pool
    /// if shared texture allocation fails on a healthy device.
    ///
    /// # Safety
    /// Caller holds `self.lock`.
    unsafe fn copy_pooled(&mut self, texture: &ID3D11Texture2D) -> Result<GpuImage> {
        let mut copy = self.pool.copy(&self.device, texture, None);
        if copy.is_err()
            && self.pool.shared
            && crate::device_loss::DeviceLost::d3d11(&self.device.device).is_none()
        {
            self.downgrade_pool();
            copy = self.pool.copy(&self.device, texture, None);
        }
        let mut enhanced = copy?.context("the enhanced pictures are all still being encoded")?;
        if self.pool.shared {
            if enhanced.ready.is_none() {
                // Downgrade and re-copy into a non-shared pool so even this transition
                // frame is non-shareable instead of reaching D3D12 with `ready: None`.
                self.downgrade_pool();
                enhanced = self
                    .pool
                    .copy(&self.device, texture, None)?
                    .context("the enhanced pictures are all still being encoded")?;
                // SAFETY: Caller holds `self.lock`.
                unsafe { self.device.context.Flush() };
            }
        } else {
            // SAFETY: Caller holds `self.lock`.
            unsafe { self.device.context.Flush() };
        }
        Ok(enhanced)
    }
    fn downgrade_pool(&mut self) {
        // Dropping the previous `GpuPool` runs `clear_textures()`, evicting every pooled
        // shared texture from `Compute::opened` via `d3d11_signal.forget(...)`.
        self.pool = GpuPool::default();
        if let Some(passes) = self.proxy.as_mut() {
            passes.pooled_targets.clear();
        }
    }
    /// # Safety
    /// The caller holds no multithread lock of the device.
    unsafe fn enhance(&mut self, image: &GpuImage) -> Result<GpuImage> {
        // SAFETY: VSR runs outside `self.lock` (matching adapter lock order);
        // our passes, pool operations, and fence/flush run under `self.lock`.
        unsafe {
            if image.pixel == Pixel::Bgra8 && self.scale_percent == RTX_VIDEO_SCALE_DEFAULT {
                let texture = self.vsr(image.texture.as_raw())?;
                self.lock.Enter();
                // Direct 1:1 SDR path: release proxy textures/views immediately instead of
                // pinning scaled/HDR proxy resources in VRAM.
                self.proxy = None;
                let result = self.copy_pooled(&texture);
                self.lock.Leave();
                let mut enhanced = result?;
                enhanced.inherit(image);
                return Ok(enhanced);
            }
            let is_hdr = image.pixel == Pixel::RgbaF16;
            let model_size = (
                scaled_dimension(image.width, self.scale_percent),
                scaled_dimension(image.height, self.scale_percent),
            );
            self.lock.Enter();
            let prepared = (|| -> Result<(ID3D11ShaderResourceView, *mut c_void)> {
                if self.proxy.is_none() {
                    self.proxy = Some(ProxyPasses::new(&self.device)?);
                }
                let passes = self.proxy.as_mut().unwrap();
                passes.size(
                    &self.device,
                    (image.width, image.height),
                    model_size,
                    image.pixel,
                )?;
                let copy = passes.original(&self.device, image)?;
                passes.prepare(
                    &self.device,
                    &copy,
                    (image.width, image.height),
                    model_size,
                    is_hdr,
                );
                // Flush the prepared proxy pass before VSR reads it on NGX/CUDA.
                self.device.context.Flush();
                Ok((copy, passes.proxy.as_raw()))
            })();
            self.lock.Leave();
            let (original, proxy) = prepared?;
            let vsr_out = self.vsr(proxy)?;
            self.lock.Enter();
            let result = self.resolve_output(image, &original, &vsr_out, model_size, is_hdr);
            self.lock.Leave();
            let mut enhanced = result?;
            enhanced.inherit(image);
            Ok(enhanced)
        }
    }
    /// Resolve the scaled-proxy or HDR enhancement pass directly into a pooled
    /// shared RTV texture (eliminating an extra copy) when D3D11->D3D12 fencing
    /// is available, or fall back to an internal target + pool copy.
    ///
    /// # Safety
    /// Caller holds `self.lock`.
    unsafe fn resolve_output(
        &mut self,
        image: &GpuImage,
        original: &ID3D11ShaderResourceView,
        vsr_out: &ID3D11Texture2D,
        model_size: (u32, u32),
        is_hdr: bool,
    ) -> Result<GpuImage> {
        let dxgi_format = if is_hdr {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        // SAFETY: Caller holds `self.lock`; all resources live on `self.device`.
        unsafe {
            if self.pool.shared {
                match self.pool.acquire_texture(
                    &self.device,
                    image.width,
                    image.height,
                    dxgi_format,
                ) {
                    Ok(Some(texture)) => {
                        let passes = self.proxy.as_mut().unwrap();
                        let rtv = passes.pooled_target(
                            &self.device,
                            texture.as_ref(),
                            image.width,
                            image.height,
                            image.pixel,
                        )?;
                        passes.resolve_into(
                            &self.device,
                            original,
                            vsr_out,
                            &rtv,
                            (image.width, image.height),
                            model_size,
                            is_hdr,
                        )?;
                        if let Some(ready) = self.pool.signal_shared_d3d11(&self.device) {
                            return Ok(GpuImage::from_texture(
                                self.device.clone(),
                                texture,
                                image.width,
                                image.height,
                                image.pixel,
                                Some(ready),
                            ));
                        }
                        tracing::debug!(
                            "RTX Video shared D3D11 fence signal unavailable; copying into non-shared pool"
                        );
                        self.downgrade_pool();
                        // Copy the already-resolved pixels into the fresh non-shared pool
                        // so this transition frame is non-shareable too.
                        return self.copy_pooled(texture.as_ref());
                    }
                    Ok(None) => bail!("the enhanced pictures are all still being encoded"),
                    Err(error)
                        if crate::device_loss::DeviceLost::d3d11(&self.device.device).is_none() =>
                    {
                        tracing::debug!(
                            %error,
                            "RTX Video shared RTV pool unavailable; falling back to non-shared pool"
                        );
                        self.downgrade_pool();
                    }
                    Err(error) => return Err(error),
                }
            }
            let passes = self.proxy.as_mut().unwrap();
            let (output, rtv) =
                passes.fallback_target(&self.device, image.width, image.height, image.pixel)?;
            passes.resolve_into(
                &self.device,
                original,
                vsr_out,
                &rtv,
                (image.width, image.height),
                model_size,
                is_hdr,
            )?;
            self.copy_pooled(&output)
        }
    }
    /// NGX's VSR over `input` at its own size.
    unsafe fn vsr(&mut self, input: *mut c_void) -> Result<ID3D11Texture2D> {
        // SAFETY: `state` is the live NGX state on this device and `input` a live texture on it;
        // the caller holds no multithread lock, which the adapter takes after its own. NGX's
        // output is only borrowed while it is read.
        unsafe {
            let mut error = 0;
            let output = (self.convert)(self.state, input, self.quality, &mut error);
            let texture = ID3D11Texture2D::from_raw_borrowed(&output)
                .with_context(|| format!("RTX Video enhancement failed: {}", describe(error)))?;
            Ok(texture.clone())
        }
    }
}
/// Wait for previously submitted D3D11 work on `device`'s context to finish on the GPU
/// before releasing NGX features/state, avoiding freeing in-flight NGX resources on toggle-off.
pub(crate) fn drain_d3d11_work(device: &Device, lock: &ID3D11Multithread) {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: `device` and `lock` belong to the same live multithread-protected D3D11 device.
    let query = unsafe {
        lock.Enter();
        let created = device.device.CreateQuery(&desc, Some(&mut query));
        let issued = if created.is_ok()
            && let Some(q) = query
        {
            device.context.End(&q);
            device.context.Flush();
            Some(q)
        } else {
            device.context.Flush();
            None
        };
        lock.Leave();
        issued
    };
    let Some(query) = query else {
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    let mut done = windows::core::BOOL(0);
    while std::time::Instant::now() < deadline {
        // SAFETY: `query` is a live event query on `device`, and `done` is a live `BOOL` local.
        let res = unsafe {
            lock.Enter();
            let res = device.context.GetData(
                &query,
                Some((&raw mut done).cast()),
                std::mem::size_of::<windows::core::BOOL>() as u32,
                0,
            );
            lock.Leave();
            res
        };
        match res {
            Ok(()) if done.as_bool() => return,
            Ok(()) => std::thread::sleep(std::time::Duration::from_millis(1)),
            Err(_) => return,
        }
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        // Drain in-flight D3D11 NGX/resolve commands before releasing views and calling
        // `NVSDK_NGX_D3D11_ReleaseFeature`/`Shutdown1`.
        drain_d3d11_work(&self.device, &self.lock);
        // Release any cached SRV/RTV referencing NGX's output texture before
        // tearing down the NGX state.
        self.proxy = None;
        // SAFETY: `state` came from create and is destroyed once, here; `_dll` is dropped after
        // this.
        unsafe {
            (self.destroy)(self.state);
        }
        self.state = ptr::null_mut();
    }
}

/// Constant buffer layout matching `cbuffer Settings : register(b0)` in `rtx_video.hlsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProxyConstants {
    source_width: u32,
    source_height: u32,
    model_width: u32,
    model_height: u32,
    is_hdr: u32,
    padding: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<ProxyConstants>() == 32);

impl ProxyConstants {
    fn new(source: (u32, u32), model: (u32, u32), is_hdr: bool) -> Self {
        Self {
            source_width: source.0,
            source_height: source.1,
            model_width: model.0,
            model_height: model.1,
            is_hdr: u32::from(is_hdr),
            padding: [0; 3],
        }
    }
}

/// A shader resource view of `texture`.
unsafe fn view(device: &Device, texture: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
    let mut view = None;
    // SAFETY: `texture` is a live texture on `device`.
    unsafe {
        device
            .device
            .CreateShaderResourceView(texture, None, Some(&mut view))
            .context("the picture cannot be read by a shader")?;
    }
    view.context("D3D11 returned no shader view")
}

/// The scaled-proxy and HDR picture's two passes around the model, and their textures.
struct ProxyPasses {
    vertex: ID3D11VertexShader,
    prepare: ID3D11PixelShader,
    resolve: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
    last_constants: Option<ProxyConstants>,
    proxy: ID3D11Texture2D,
    proxy_view: ID3D11ShaderResourceView,
    proxy_target: ID3D11RenderTargetView,
    /// Lazy fallback render target used only when shared RTV pooling is
    /// unavailable.
    fallback_output: Option<(Pixel, ID3D11Texture2D, ID3D11RenderTargetView)>,
    source_shape: (u32, u32),
    model_shape: (u32, u32),
    output_pixel: Pixel,
    /// Views of the pictures this pass prepared, kept while the capture pool hands the same
    /// textures again: making one every frame cost the render thread a call and a lock turn.
    originals: Vec<Original>,
    /// Cached shader resource view for NGX's VSR output texture.
    enhanced_view: Option<(usize, u32, u32, ID3D11ShaderResourceView)>,
    /// Cached render target views for pooled textures rendered into directly.
    pooled_targets: Vec<(usize, u32, u32, Pixel, ID3D11RenderTargetView)>,
}
/// A picture's view, with the live upstream capture texture, size and format it was made for.
struct Original {
    weak: std::sync::Weak<ID3D11Texture2D>,
    width: u32,
    height: u32,
    pixel: Pixel,
    view: ID3D11ShaderResourceView,
}
impl ProxyPasses {
    fn new(device: &Device) -> Result<Self> {
        // SAFETY: `device` is a live D3D11 device; each bytecode blob outlives its call.
        unsafe {
            let mut vertex = None;
            let mut prepare = None;
            let mut resolve = None;
            device.device.CreateVertexShader(
                bytecode(b"vertex\0", b"vs_5_0\0")?,
                None,
                Some(&mut vertex),
            )?;
            device.device.CreatePixelShader(
                bytecode(b"prepare\0", b"ps_5_0\0")?,
                None,
                Some(&mut prepare),
            )?;
            device.device.CreatePixelShader(
                bytecode(b"resolve\0", b"ps_5_0\0")?,
                None,
                Some(&mut resolve),
            )?;
            let mut sampler = None;
            device.device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            let mut constants = None;
            device.device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<ProxyConstants>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut constants),
            )?;
            let (proxy, proxy_view, proxy_target) =
                target(device, 1, 1, DXGI_FORMAT_B8G8R8A8_UNORM)?;
            Ok(Self {
                vertex: vertex.context("no vertex shader")?,
                prepare: prepare.context("no prepare shader")?,
                resolve: resolve.context("no resolve shader")?,
                sampler: sampler.context("no linear clamp sampler")?,
                constants: constants.context("no proxy constant buffer")?,
                last_constants: None,
                proxy,
                proxy_view,
                proxy_target,
                fallback_output: None,
                source_shape: (1, 1),
                model_shape: (1, 1),
                output_pixel: Pixel::RgbaF16,
                originals: Vec::new(),
                enhanced_view: None,
                pooled_targets: Vec::new(),
            })
        }
    }
    /// A shader view of `image`'s texture, kept while the capture pool hands the same picture.
    ///
    /// # Safety
    /// The caller holds the device's multithread lock and `image` is a live picture on it.
    unsafe fn original(
        &mut self,
        device: &Device,
        image: &GpuImage,
    ) -> Result<ID3D11ShaderResourceView> {
        // Evict SRVs whose upstream pool textures were dropped (e.g. pool replaced at the
        // same resolution) so dead capture textures do not stay pinned in VRAM.
        self.originals.retain(|o| o.weak.strong_count() > 0);
        let ptr = std::sync::Arc::as_ptr(&image.texture);
        if let Some(found) = self.originals.iter().find(|original| {
            std::ptr::eq(original.weak.as_ptr(), ptr)
                && (original.width, original.height, original.pixel)
                    == (image.width, image.height, image.pixel)
        }) {
            return Ok(found.view.clone());
        }
        // SAFETY: `image`'s texture is live on `device`.
        let created = unsafe { view(device, image.texture.as_ref()) }?;
        // The capture pool rotates up to 8 textures; clear if shapes rotated.
        if self.originals.len() >= 8 {
            self.originals.clear();
        }
        self.originals.push(Original {
            weak: std::sync::Arc::downgrade(&image.texture),
            width: image.width,
            height: image.height,
            pixel: image.pixel,
            view: created.clone(),
        });
        Ok(created)
    }
    /// Cached shader resource view for NGX's VSR output texture.
    ///
    /// # Safety
    /// Caller holds the device's multithread lock and `enhanced` is live on `device`.
    unsafe fn enhanced_view(
        &mut self,
        device: &Device,
        enhanced: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<ID3D11ShaderResourceView> {
        let raw = enhanced.as_raw() as usize;
        if let Some((cached_raw, w, h, cached_view)) = &self.enhanced_view
            && (*cached_raw, *w, *h) == (raw, width, height)
        {
            return Ok(cached_view.clone());
        }
        // SAFETY: `enhanced` is a live texture on `device`.
        let created = unsafe { view(device, enhanced) }?;
        self.enhanced_view = Some((raw, width, height, created.clone()));
        Ok(created)
    }
    /// Cached render target view for a pooled texture.
    ///
    /// # Safety
    /// Caller holds the device's multithread lock and `texture` is live on `device`.
    unsafe fn pooled_target(
        &mut self,
        device: &Device,
        texture: &ID3D11Texture2D,
        width: u32,
        height: u32,
        pixel: Pixel,
    ) -> Result<ID3D11RenderTargetView> {
        let raw = texture.as_raw() as usize;
        if let Some((_, _, _, _, rtv)) = self
            .pooled_targets
            .iter()
            .find(|(k, w, h, p, _)| (*k, *w, *h, *p) == (raw, width, height, pixel))
        {
            return Ok(rtv.clone());
        }
        let mut render = None;
        // SAFETY: `texture` is a live RTV-bound texture on `device`.
        unsafe {
            device
                .device
                .CreateRenderTargetView(texture, None, Some(&mut render))?;
        }
        let rtv = render.context("D3D11 returned no pooled render view")?;
        if self.pooled_targets.len() >= 8 {
            self.pooled_targets.clear();
        }
        self.pooled_targets
            .push((raw, width, height, pixel, rtv.clone()));
        Ok(rtv)
    }
    fn fallback_target(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
        pixel: Pixel,
    ) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView)> {
        if let Some((cached_pixel, texture, rtv)) = &self.fallback_output
            && *cached_pixel == pixel
        {
            return Ok((texture.clone(), rtv.clone()));
        }
        let format = if pixel == Pixel::RgbaF16 {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        let (texture, _, rtv) = target(device, width, height, format)?;
        self.fallback_output = Some((pixel, texture.clone(), rtv.clone()));
        Ok((texture, rtv))
    }
    /// Makes the proxy texture `model_shape` and drops stale views when source
    /// dimensions, model scale, or output format change.
    fn size(
        &mut self,
        device: &Device,
        source_shape: (u32, u32),
        model_shape: (u32, u32),
        output_pixel: Pixel,
    ) -> Result<()> {
        if self.source_shape != source_shape || self.output_pixel != output_pixel {
            self.originals.clear();
            self.pooled_targets.clear();
            self.fallback_output = None;
            self.source_shape = source_shape;
            self.output_pixel = output_pixel;
        }
        if self.model_shape == model_shape {
            return Ok(());
        }
        self.enhanced_view = None;
        (self.proxy, self.proxy_view, self.proxy_target) = target(
            device,
            model_shape.0,
            model_shape.1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        )?;
        self.model_shape = model_shape;
        Ok(())
    }
    /// Upload `constants` into the proxy constant buffer only when they change.
    ///
    /// # Safety
    /// The caller holds the device's multithread lock.
    unsafe fn upload_constants(
        &mut self,
        context: &ID3D11DeviceContext,
        constants: ProxyConstants,
    ) {
        if self.last_constants != Some(constants) {
            // SAFETY: `self.constants` is a live 32-byte constant buffer on this device and
            // `constants` is a live `#[repr(C)]` 32-byte value.
            unsafe {
                context.UpdateSubresource(
                    &self.constants,
                    0,
                    None,
                    (&constants as *const ProxyConstants).cast(),
                    0,
                    0,
                );
            }
            self.last_constants = Some(constants);
        }
    }
    /// # Safety
    /// The caller holds the device's multithread lock and has uploaded current constants.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &self,
        device: &Device,
        shader: &ID3D11PixelShader,
        views: &[Option<ID3D11ShaderResourceView>],
        target: &ID3D11RenderTargetView,
        width: u32,
        height: u32,
    ) {
        let context = &device.context;
        // SAFETY: every bound object is live on this device; the bindings are cleared after the
        // draw, and the other passes on this context set their own state.
        unsafe {
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.RSSetState(None);
            context.OMSetBlendState(None, None, u32::MAX);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.,
                MaxDepth: 1.,
                ..Default::default()
            }]));
            context.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.PSSetShaderResources(0, Some(views));
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.PSSetShader(shader, None);
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None, None, None]));
            context.PSSetSamplers(0, Some(&[None]));
            context.PSSetConstantBuffers(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
        }
    }
    unsafe fn prepare(
        &mut self,
        device: &Device,
        original: &ID3D11ShaderResourceView,
        source_shape: (u32, u32),
        model_shape: (u32, u32),
        is_hdr: bool,
    ) {
        // SAFETY: the caller holds the device's multithread lock, as `upload_constants` and
        // `draw` require; the view and target are live on `device`.
        unsafe {
            self.upload_constants(
                &device.context,
                ProxyConstants::new(source_shape, model_shape, is_hdr),
            );
            self.draw(
                device,
                &self.prepare,
                &[Some(original.clone())],
                &self.proxy_target,
                model_shape.0,
                model_shape.1,
            );
        }
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn resolve_into(
        &mut self,
        device: &Device,
        original: &ID3D11ShaderResourceView,
        enhanced: &ID3D11Texture2D,
        output_target: &ID3D11RenderTargetView,
        source_shape: (u32, u32),
        model_shape: (u32, u32),
        is_hdr: bool,
    ) -> Result<()> {
        // SAFETY: the caller holds the device's multithread lock, as `upload_constants` and
        // `draw` require; both textures and `output_target` are live on `device`.
        unsafe {
            let enhanced = self.enhanced_view(device, enhanced, model_shape.0, model_shape.1)?;
            self.upload_constants(
                &device.context,
                ProxyConstants::new(source_shape, model_shape, is_hdr),
            );
            self.draw(
                device,
                &self.resolve,
                &[
                    Some(original.clone()),
                    Some(self.proxy_view.clone()),
                    Some(enhanced),
                ],
                output_target,
                source_shape.0,
                source_shape.1,
            );
            Ok(())
        }
    }
}

/// A render target texture with its shader and target views.
fn target(
    device: &Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<(
    ID3D11Texture2D,
    ID3D11ShaderResourceView,
    ID3D11RenderTargetView,
)> {
    // SAFETY: `device` is a live D3D11 device and the descriptor outlives the call.
    unsafe {
        let mut texture = None;
        device.device.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                ..Default::default()
            },
            None,
            Some(&mut texture),
        )?;
        let texture = texture.context("D3D11 returned no texture")?;
        let shader = view(device, &texture)?;
        let mut render = None;
        device
            .device
            .CreateRenderTargetView(&texture, None, Some(&mut render))?;
        Ok((
            texture,
            shader,
            render.context("D3D11 returned no render view")?,
        ))
    }
}

/// Precompiled DXBC bytecode for `entry` of `shaders/rtx_video.hlsl`.
fn bytecode(entry: &'static [u8], target: &'static [u8]) -> Result<&'static [u8]> {
    butterpollo_win_abi::shaders::rtx_video_shader_bytecode(entry, target)
        .context("missing precompiled RTX Video shader bytecode")
}

#[cfg(test)]
mod tests {
    /// Every RTX Video proxy/resolve pass ships precompiled DXBC bytecode, without a GPU.
    #[test]
    fn hdr_passes_compile() {
        let entries: [(&'static [u8], &'static [u8]); 3] = [
            (b"vertex\0", b"vs_5_0\0"),
            (b"prepare\0", b"ps_5_0\0"),
            (b"resolve\0", b"ps_5_0\0"),
        ];
        for (entry, target) in entries {
            let code = super::bytecode(entry, target).unwrap();
            assert!(code.starts_with(b"DXBC"));
        }
    }

    #[test]
    fn proxy_constants_match_hlsl_cbuffer_layout() {
        assert_eq!(std::mem::size_of::<super::ProxyConstants>(), 32);
        let sdr = super::ProxyConstants::new((1920, 1080), (1440, 810), false);
        assert_eq!(sdr.source_width, 1920);
        assert_eq!(sdr.source_height, 1080);
        assert_eq!(sdr.model_width, 1440);
        assert_eq!(sdr.model_height, 810);
        assert_eq!(sdr.is_hdr, 0);
        let hdr = super::ProxyConstants::new((3840, 2160), (2880, 1620), true);
        assert_eq!(hdr.is_hdr, 1);
    }
}
