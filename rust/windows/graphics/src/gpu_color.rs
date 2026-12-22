//! D3D11 conversion owned by the Rust host. No readback or vendor tone mapping.

use crate::capture::{Device, GpuImage, Pixel};
use anyhow::{Context, Result, bail};
use std::{borrow::Cow, sync::Arc};
use windows::{
    Win32::Graphics::{Direct3D::Fxc::*, Direct3D11::*, Dxgi::Common::*},
    core::PCSTR,
};

// Resize scRGB in linear light, convert Rec.709 to Rec.2020, apply absolute
// ST.2084 (1.0 scRGB = 80 nits), then convert into limited YUV.
// R16/R16G16 render views address the two P010 planes; stored codes occupy the
// upper ten bits. Standard chroma is filtered at the left luma sample's
// horizontal position, vertically centred, including during scaling; PQ
// chroma is filtered in light and then coded (`leftChroma`).
use butterpollo_win_abi::shaders::{COLOR_HLSL as SHADER, shader_bytecode};

/// The precompiled bytecode for `entry` and `target`, or the HLSL compiled now.
///
/// # Safety
///
/// `entry` and `target` must be NUL-terminated.
unsafe fn compile(entry: &'static [u8], target: &'static [u8]) -> Result<Cow<'static, [u8]>> {
    if let Some(bytecode) = shader_bytecode(entry, target) {
        return Ok(Cow::Borrowed(bytecode));
    }
    // SAFETY: `SHADER` is passed with its exact length, callers pass NUL-terminated `entry` and
    // `target`, and each blob is read only within GetBufferSize bytes while it is still alive.
    unsafe {
        let mut code = None;
        let mut errors = None;
        let result = D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(error) = result {
            let detail = errors
                .map(|blob| {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast(),
                        blob.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            bail!("HDR shader compilation: {error}: {detail}");
        }
        let code = code.context("shader compiler returned no bytecode")?;
        Ok(Cow::Owned(
            std::slice::from_raw_parts(code.GetBufferPointer().cast(), code.GetBufferSize())
                .to_vec(),
        ))
    }
}

struct Target {
    texture: Arc<ID3D11Texture2D>,
    unordered: [Option<ID3D11UnorderedAccessView>; 2],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Nv12,
    P010,
    /// NVENC's 8-bit native 4:4:4 (`nvenc::Input444::Ayuv`): one packed
    /// AYUV picture, written through an R8G8B8A8_UINT view.
    Ayuv,
    /// NVENC's 10-bit native 4:4:4 (`nvenc::Input444::Planar16`): the Y, U
    /// and V planes stacked in one R16_UINT texture three pictures tall.
    Planes444,
}
impl Layout {
    fn of(config: &butterpollo_media_policy::rtsp::Negotiated) -> Self {
        match (config.yuv444, config.ten_bit()) {
            (false, false) => Self::Nv12,
            (false, true) => Self::P010,
            (true, _) => match butterpollo_media_policy::nvenc::input_444(config.ten_bit()) {
                butterpollo_media_policy::nvenc::Input444::Ayuv => Self::Ayuv,
                butterpollo_media_policy::nvenc::Input444::Planar16 => Self::Planes444,
            },
        }
    }
    /// The target texture's format, and the formats of its luma (or only)
    /// and chroma UAV views.
    // The 4:4:4 texture and view formats are ported from LizardByte Sunshine
    // src/platform/windows/display_vram.cpp and src/nvenc/nvenc_utils.cpp
    // (ec2676b60bb8220a1807fc761bc2157e5e6dba63), GPL-3.0.
    fn formats(self) -> (DXGI_FORMAT, DXGI_FORMAT, Option<DXGI_FORMAT>) {
        match self {
            Self::Nv12 => (
                DXGI_FORMAT_NV12,
                DXGI_FORMAT_R8_UNORM,
                Some(DXGI_FORMAT_R8G8_UNORM),
            ),
            Self::P010 => (
                DXGI_FORMAT_P010,
                DXGI_FORMAT_R16_UNORM,
                Some(DXGI_FORMAT_R16G16_UNORM),
            ),
            Self::Ayuv => (DXGI_FORMAT_AYUV, DXGI_FORMAT_R8G8B8A8_UINT, None),
            Self::Planes444 => (DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16_UINT, None),
        }
    }
    /// The target's rows for a picture `height` rows tall.
    fn rows(self, height: u32) -> u32 {
        if self == Self::Planes444 {
            height * 3
        } else {
            height
        }
    }
}
pub(crate) struct Converter {
    gpu: Device,
    /// The context's multithread lock, held across each conversion.
    lock: ID3D11Multithread,
    compute: ID3D11ComputeShader,
    constants: [Option<ID3D11Buffer>; 1],
    luminance: [f32; 2],
    values: [u32; 20],
    dirty: bool,
    width: u32,
    height: u32,
    layout: Layout,
    targets: Vec<Target>,
    /// The couch menu's pass, while an overlay is set.
    menu: menu::Menu,
    sources: SourceViews,
}
/// Capture textures' views, by texture and the source's size and format.
type SourceViews = view_cache::ViewCache<ID3D11ShaderResourceView, (u32, u32, Pixel)>;
/// `image.texture`'s view from `cache`, made on `gpu` the first time.
fn source_view(
    cache: &mut SourceViews,
    gpu: &Device,
    image: &GpuImage,
) -> Result<ID3D11ShaderResourceView> {
    let texture = image.texture.as_ref();
    let key = windows::core::Interface::as_raw(texture) as usize;
    cache.view(key, (image.width, image.height, image.pixel), || {
        let mut view = None;
        // SAFETY: `texture` is live and on this device, which callers check
        // with `accepts_gpu_device`.
        unsafe {
            gpu.device
                .CreateShaderResourceView(texture, None, Some(&mut view))?;
        }
        view.context("no capture texture view")
    })
}
/// `cbuffer Config` in color.hlsl, for a `source` (width, height, pixel)
/// converted to the stream, as both converters fill it.
pub(crate) fn constants(
    config: &butterpollo_media_policy::rtsp::Negotiated,
    source: (u32, u32, Pixel),
    luminance: [f32; 2],
    pointer: Option<&crate::cursor::Cursor>,
) -> [u32; 20] {
    let mut values = [0; 20];
    values[..11].copy_from_slice(&[
        source.0,
        source.1,
        config.width,
        config.height,
        match source.2 {
            Pixel::Bgra8 => 0,
            Pixel::RgbaF16 => 1,
            Pixel::Rgba10Pq => 2,
        },
        hdr_constant(config),
        u32::from(config.color_matrix()),
        u32::from(config.full_range()),
        u32::from(config.ten_bit()),
        (luminance[0] / 80.).to_bits(),
        luminance[1].to_bits(),
    ]);
    values[11] = u32::from(config.chroma_packing);
    values[12..].copy_from_slice(&pointer_constants(pointer));
    values[17] = u32::from(config.sdr_tone_map);
    values[19] = tone_map_peak(0);
    values
}
/// [`constants`] for one captured picture, whose display decides `sdrDesktop`
/// and `toneMapPeak`.
pub(crate) fn frame_constants(
    config: &butterpollo_media_policy::rtsp::Negotiated,
    image: &GpuImage,
    luminance: [f32; 2],
) -> [u32; 20] {
    let display_in_hdr = image.gpu.display_in_hdr();
    let hdr_max_nits = source_max_nits(config.sdr_tone_map && !config.hdr, image);
    frame_constants_for(config, image, luminance, display_in_hdr, hdr_max_nits)
}
/// [`frame_constants`] using pre-read `display_in_hdr` and `hdr_max_nits` so
/// repeat-cache checks avoid re-reading display metadata or computing `log2`.
pub(crate) fn frame_constants_for(
    config: &butterpollo_media_policy::rtsp::Negotiated,
    image: &GpuImage,
    luminance: [f32; 2],
    display_in_hdr: Option<bool>,
    hdr_max_nits: u16,
) -> [u32; 20] {
    let source = (image.width, image.height, image.pixel);
    let sdr = sdr_desktop(image.pixel, display_in_hdr);
    let effective = effective_luminance(config.hdr, sdr != 0, luminance);
    let mut values = constants(config, source, effective, image.cursor.as_ref());
    values[18] = sdr;
    values[19] = if config.sdr_tone_map && !config.hdr && image.pixel != Pixel::Bgra8 {
        tone_map_peak(hdr_max_nits)
    } else {
        tone_map_peak(0)
    };
    values
}
/// On an SDR FP16 desktop (Win11 ACM / 10-bit SDR, `Pixel::RgbaF16` with
/// `display_in_hdr() == Some(false)`), DWM already places SDR white at `1.0`
/// scRGB (`80.0` nits), independent of Windows' HDR SDR-content brightness
/// slider or the `100.0`-nit unavailable fallback. Keep `sdrWhiteScale` at
/// `1.0` (`80.0 / 80.0`) for SDR streams so the desktop is never darkened.
pub(crate) fn effective_luminance(
    hdr_stream: bool,
    sdr_desktop: bool,
    luminance: [f32; 2],
) -> [f32; 2] {
    if !hdr_stream && sdr_desktop {
        [80.0, luminance[1]]
    } else {
        luminance
    }
}
/// `cbuffer Config`'s `toneMapPeak`: log2 of the tone mapping's source peak,
/// the display's reported `maximum_nits` within `hdr_peak_brightness`'s 400
/// to 2000 nits (BT.2100's range for the HLG system gamma), and 1000 nits,
/// Method B's own, when the display reports none.
pub(crate) fn tone_map_peak(maximum_nits: u16) -> u32 {
    let nits = match maximum_nits {
        0 => 1000.,
        nits => f32::from(nits).clamp(400., 2000.),
    };
    nits.log2().to_bits()
}
/// Display maximum luminance read only for an SDR stream with tone mapping on
/// (`tone_mapped`) of an HDR capture.
pub(crate) fn source_max_nits(tone_mapped: bool, image: &GpuImage) -> u16 {
    if tone_mapped && image.pixel != Pixel::Bgra8 {
        image.gpu.hdr_metadata().maximum_nits
    } else {
        0
    }
}
/// [`tone_map_peak`] of `image`'s display, read only for an SDR stream with
/// the tone mapping on (`tone_mapped`) of an HDR capture.
fn source_peak(tone_mapped: bool, image: &GpuImage) -> u32 {
    tone_map_peak(source_max_nits(tone_mapped, image))
}
/// Windows hands over FP16 for some SDR displays too (advanced colour, beside
/// a virtual display); those keep their SDR codes instead of being tone-mapped.
fn sdr_desktop(pixel: Pixel, in_hdr: Option<bool>) -> u32 {
    u32::from(pixel == Pixel::RgbaF16 && in_hdr == Some(false))
}
/// `cbuffer Config`'s `hdr`: 0 for SDR, 1 for PQ, 2 for HLG (`hlg` in
/// color.hlsl), which Dolby Vision 8.4's base layer is too.
fn hdr_constant(config: &butterpollo_media_policy::rtsp::Negotiated) -> u32 {
    if config.hlg() {
        2
    } else {
        u32::from(config.hdr)
    }
}
/// Packs pointer blend mode (`1` alpha, `2` logic) in the low 16 bits and optional per-cursor
/// HDR SDR-white level in nits (`80..=1000`, `0` = fall back to whole-frame `sdrWhiteScale`)
/// in the upper 16 bits.
fn pack_pointer_mode(logic: bool, sdr_white_nits: Option<f32>) -> u32 {
    let mode = if logic { 2u32 } else { 1u32 };
    let white_nits = u32::from(crate::cursor::quantize_sdr_white_nits(sdr_white_nits));
    mode | (white_nits << 16)
}

/// The pointer's part of `cbuffer Config`: position, size, blend mode, and optional
/// per-cursor HDR SDR-white level (packed in nits into the upper 16 bits of `pointerMode`;
/// 0 falls back to whole-frame `sdrWhiteScale`).
fn pointer_constants(pointer: Option<&crate::cursor::Cursor>) -> [u32; 8] {
    pointer.map_or([0; 8], |c| {
        [
            c.position[0] as u32,
            c.position[1] as u32,
            c.width,
            c.height,
            pack_pointer_mode(c.logic, c.sdr_white_nits),
            0,
            0,
            0,
        ]
    })
}
fn validate_dimensions(config: &butterpollo_media_policy::rtsp::Negotiated) -> Result<()> {
    if config.width == 0
        || config.height == 0
        || (!config.yuv444
            && config.chroma_packing == 0
            && (!config.width.is_multiple_of(2) || !config.height.is_multiple_of(2)))
    {
        bail!("GPU conversion requires nonzero dimensions, and even dimensions for 4:2:0");
    }
    Ok(())
}
fn validate_source(
    config: &butterpollo_media_policy::rtsp::Negotiated,
    source: (u32, u32, Pixel),
) -> Result<()> {
    // An HDR desktop hands an SDR stream FP16 frames, which the shader
    // takes back to sRGB; PQ has an SDR path only through the tone mapping.
    // Refusing FP16 failed every fallback from the compute queue on such a
    // desktop.
    if !config.hdr && source.2 == Pixel::Rgba10Pq && !config.sdr_tone_map {
        bail!("HDR surface supplied to an SDR converter (hdr_sdr_tone_map is off)");
    }
    Ok(())
}
fn set_luminance_values(values: &mut [u32; 20], dirty: &mut bool, luminance: [f32; 2]) {
    // Kept in step with `constants`.
    let white = (luminance[0] / 80.).to_bits();
    let scale = luminance[1].to_bits();
    if values[9] != white || values[10] != scale {
        values[9] = white;
        values[10] = scale;
        *dirty = true;
    }
}
fn prepare_source_views(
    gpu: &Device,
    sources: &mut SourceViews,
    values: &mut [u32; 20],
    dirty: &mut bool,
    image: &GpuImage,
    luminance: [f32; 2],
) -> Result<[Option<ID3D11ShaderResourceView>; 2]> {
    // A fence-ring image orders graphics-queue readers only when they need it.
    image.order_d3d11()?;
    let pointer = image.cursor.as_ref();
    let pointer_values = pointer_constants(pointer);
    // The words past `pointerMode` belong to the tone mapping.
    if values[12..17] != pointer_values[..5] {
        values[12..17].copy_from_slice(&pointer_values[..5]);
        *dirty = true;
    }
    let sdr = sdr_desktop(image.pixel, image.gpu.display_in_hdr());
    if values[18] != sdr {
        values[18] = sdr;
        *dirty = true;
    }
    set_luminance_values(
        values,
        dirty,
        effective_luminance(values[5] != 0, sdr != 0, luminance),
    );
    // `toneMap` and `hdr`, as `constants` set them.
    let peak = source_peak(values[17] != 0 && values[5] == 0, image);
    if values[19] != peak {
        values[19] = peak;
        *dirty = true;
    }
    let source = source_view(sources, gpu, image)?;
    let pointer_view = pointer.map(|c| c.d3d11_view(gpu)).transpose()?;
    Ok([Some(source), pointer_view])
}
impl Converter {
    pub fn new(
        gpu: &Device,
        config: &butterpollo_media_policy::rtsp::Negotiated,
        source: (u32, u32, Pixel),
    ) -> Result<Self> {
        validate_dimensions(config)?;
        validate_source(config, source)?;
        // SAFETY: `gpu.device` is a live D3D11 device, `compile` gets NUL-terminated names, and
        // every descriptor and the 80-byte `values` outlive the calls that read them.
        unsafe {
            let layout = Layout::of(config);
            let compute_entry: &'static [u8] = match (config.chroma_packing != 0, layout) {
                (true, _) => b"chroma_pack_cs\0",
                (false, Layout::Nv12 | Layout::P010) => b"yuv420_cs\0",
                (false, Layout::Ayuv) => b"yuv444_ayuv_cs\0",
                (false, Layout::Planes444) => b"yuv444_planes_cs\0",
            };
            let mut compute = None;
            gpu.device.CreateComputeShader(
                &compile(compute_entry, b"cs_5_0\0")?,
                None,
                Some(&mut compute),
            )?;
            let values = constants(config, source, [100., 1.], None);
            let mut constants = None;
            gpu.device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 80,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&D3D11_SUBRESOURCE_DATA {
                    pSysMem: values.as_ptr().cast(),
                    ..Default::default()
                }),
                Some(&mut constants),
            )?;
            Ok(Self {
                gpu: gpu.clone(),
                lock: windows::core::Interface::cast(&gpu.context)?,
                compute: compute.context("no compute shader")?,
                constants: [Some(constants.unwrap())],
                luminance: [100., 1.],
                values,
                dirty: false,
                width: config.coded_size().0,
                height: config.coded_size().1,
                layout,
                targets: vec![],
                menu: Default::default(),
                sources: Default::default(),
            })
        }
    }
    pub fn set_luminance(&mut self, luminance: [f32; 2]) {
        self.luminance = luminance;
        let effective = effective_luminance(self.values[5] != 0, self.values[18] != 0, luminance);
        set_luminance_values(&mut self.values, &mut self.dirty, effective);
    }
    /// Draw `overlay` over the next conversions, or stop with `None`.
    pub fn set_overlay(&mut self, overlay: Option<&crate::overlay::Overlay>) {
        self.menu.set(overlay);
    }
    /// Panel images uploaded and menu passes run so far.
    #[cfg(test)]
    pub(crate) fn menu_counts(&self) -> (u64, u64) {
        (self.menu.uploads, self.menu.passes)
    }
    fn target(&mut self) -> Result<usize> {
        if let Some(index) = self
            .targets
            .iter()
            .position(|t| Arc::strong_count(&t.texture) == 1)
        {
            return Ok(index);
        }
        if self.targets.len() >= 8 {
            bail!("GPU conversion queue reached its bounded limit");
        }
        let (format, luma_view, chroma_view) = self.layout.formats();
        // SAFETY: `gpu.device` is live, each descriptor outlives its call, and the views target the
        // new texture.
        unsafe {
            let mut texture = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.layout.rows(self.height),
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0
                    | D3D11_BIND_SHADER_RESOURCE.0
                    | D3D11_BIND_UNORDERED_ACCESS.0) as u32,
                ..Default::default()
            };
            self.gpu
                .device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .context("GPU YUV texture allocation")?;
            let texture = texture.unwrap();
            let make_uav = |format| -> Result<ID3D11UnorderedAccessView> {
                let mut view = None;
                self.gpu.device.CreateUnorderedAccessView(
                    &texture,
                    Some(&D3D11_UNORDERED_ACCESS_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
                        },
                    }),
                    Some(&mut view),
                )?;
                view.context("no GPU conversion UAV")
            };
            let unordered = [
                Some(make_uav(luma_view).context("GPU YUV luma UAV")?),
                chroma_view
                    .map(|f| make_uav(f).context("GPU YUV chroma UAV"))
                    .transpose()?,
            ];
            self.targets.push(Target {
                texture: Arc::new(texture),
                unordered,
            });
            Ok(self.targets.len() - 1)
        }
    }
    fn source_views(&mut self, image: &GpuImage) -> Result<[Option<ID3D11ShaderResourceView>; 2]> {
        prepare_source_views(
            &self.gpu,
            &mut self.sources,
            &mut self.values,
            &mut self.dirty,
            image,
            self.luminance,
        )
    }
    pub fn convert(&mut self, image: &GpuImage) -> Result<Arc<ID3D11Texture2D>> {
        let index = self.target()?;
        let source = self.source_views(image)?;
        let packing = self.values[11];
        let menu = self.menu.prepare(
            &self.gpu,
            &self.values,
            match (self.layout, packing) {
                (Layout::Ayuv | Layout::Planes444, _) => [1, 1],
                (_, 1) => [2, 1],
                _ => [2, 2],
            },
            match (self.layout, packing) {
                (Layout::Ayuv, _) => b"yuv444_ayuv_menu_cs\0",
                (Layout::Planes444, _) => b"yuv444_planes_menu_cs\0",
                (_, 0) => b"yuv420_menu_cs\0",
                _ => b"chroma_pack_menu_cs\0",
            },
        )?;
        // SAFETY: The context is held from Enter to Leave with no early return between, all bound
        // objects are on this device, and `values` is the buffer's 80 bytes.
        unsafe {
            let context = &self.gpu.context;
            // Capture and the codec share this device. Keep the complete draw
            // together rather than merely protecting individual context calls.
            let lock = &self.lock;
            lock.Enter();
            if self.dirty {
                context.UpdateSubresource(
                    self.constants[0].as_ref().unwrap(),
                    0,
                    None,
                    self.values.as_ptr().cast(),
                    0,
                    0,
                );
                self.dirty = false;
            }
            if let Some(menu) = &menu {
                menu.update(context);
            }
            let target = &self.targets[index];
            context.CSSetShader(&self.compute, None);
            context.CSSetShaderResources(0, Some(&source));
            context.CSSetConstantBuffers(0, Some(&self.constants));
            let count = if target.unordered[1].is_some() { 2 } else { 1 };
            context.CSSetUnorderedAccessViews(0, count, Some(target.unordered.as_ptr()), None);
            let groups_x = self.width.div_ceil(16);
            let groups_y =
                if !matches!(self.layout, Layout::Ayuv | Layout::Planes444) && packing == 2 {
                    (self.height / 2).div_ceil(16)
                } else {
                    self.height.div_ceil(16)
                };
            context.Dispatch(groups_x, groups_y, 1);
            if let Some(menu) = &menu {
                menu.dispatch(context);
            }
            context.CSSetUnorderedAccessViews(0, count, Some([None, None].as_ptr()), None);
            context.CSSetShaderResources(0, Some(&[None, None]));
            context.CSSetShader(None, None);
            context.Flush();
            lock.Leave();
        }
        Ok(self.targets[index].texture.clone())
    }
}
mod hdr_stats;
mod menu;
mod planar;
mod view_cache;
pub(crate) use hdr_stats::HdrStats;
pub(crate) use planar::{PlanarConverter, planar_textures};
#[cfg(test)]
mod tests;
