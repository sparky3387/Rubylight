//! Separately supplied hardware pointer (Desktop Duplication and `rubylight-vdisplay`).
mod cache;
pub(crate) use cache::ShapeCache;

use crate::capture::Device;
use anyhow::{Result, bail};
use windows::Win32::Graphics::{
    Direct3D11::*,
    Dxgi::{Common::*, *},
};

/// Quantizes an optional per-cursor HDR white level in nits to the packed integer
/// representation used by `color.hlsl` (`80..=1000`, or `0` when absent, non-positive,
/// or non-finite so the shader falls back to whole-frame `sdrWhiteScale`).
pub(crate) fn quantize_sdr_white_nits(sdr_white_nits: Option<f32>) -> u16 {
    sdr_white_nits
        .filter(|n| n.is_finite() && *n > 0.0)
        .map_or(0u16, |n| n.round().clamp(80.0, 1000.0) as u16)
}

/// Raw pixel encoding of a hardware pointer shape from DXGI or `rubylight-vdisplay`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RawShapeKind {
    /// 32bpp BGRA straight alpha.
    Alpha,
    /// 32bpp BGR color with XOR mask byte in channel 3 (0 = opaque replace, non-zero = XOR).
    MaskedColor,
    /// 1bpp AND mask followed by 1bpp XOR mask (`height = 2 * cursor_height`).
    Monochrome,
}

/// Raw cursor shape fields `(kind, width, raw_height, pitch, hotspot, bytes)`.
pub(crate) type RawShape<'a> = (RawShapeKind, u32, u32, u32, [i32; 2], &'a [u8]);

pub(crate) struct Shape {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
    pub(crate) logic: bool,
}

pub(crate) fn decode_raw(
    kind: RawShapeKind,
    width: u32,
    raw_height: u32,
    pitch: u32,
    bytes: &[u8],
) -> Result<Shape> {
    let mono = kind == RawShapeKind::Monochrome;
    let masked = kind == RawShapeKind::MaskedColor;
    let height = if mono { raw_height / 2 } else { raw_height };
    let row = if mono {
        width.div_ceil(8)
    } else {
        width.saturating_mul(4)
    };
    if width == 0
        || height == 0
        || width > 1024
        || height > 1024
        || pitch < row
        || (mono && !raw_height.is_multiple_of(2))
        || u64::from(pitch) * u64::from(raw_height) > bytes.len() as u64
    {
        bail!("invalid desktop pointer dimensions or pitch");
    }
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height as usize {
        for x in 0..width as usize {
            if mono {
                let offset = y * pitch as usize + x / 8;
                let bit = 0x80 >> (x % 8);
                let and = bytes[offset] & bit != 0;
                let xor = bytes[offset + height as usize * pitch as usize] & bit != 0;
                let value = if xor { 255 } else { 0 };
                // Logic alpha: 0 transparent, 128 XOR, 255 replacement.
                pixels.extend([
                    value,
                    value,
                    value,
                    if and { if xor { 128 } else { 0 } } else { 255 },
                ]);
            } else {
                let offset = y * pitch as usize + x * 4;
                let p = &bytes[offset..offset + 4];
                pixels.extend([
                    p[2],
                    p[1],
                    p[0],
                    if masked {
                        if p[3] == 0 { 255 } else { 128 }
                    } else {
                        p[3]
                    },
                ]);
            }
        }
    }
    Ok(Shape {
        width,
        height,
        pixels,
        logic: mono || masked,
    })
}

fn decode(info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, bytes: &[u8]) -> Result<Shape> {
    let kind = if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        RawShapeKind::Monochrome
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        RawShapeKind::MaskedColor
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        RawShapeKind::Alpha
    } else {
        bail!("unsupported desktop pointer shape");
    };
    decode_raw(kind, info.Width, info.Height, info.Pitch, bytes)
}
fn create_d3d11_view(
    gpu: &Device,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<ID3D11ShaderResourceView> {
    let mut texture = None;
    let mut view = None;
    // SAFETY: `pixels` holds `width * height` RGBA pixels (it comes from decode or a Cursor
    // built from it) and outlives the call, and the out-parameters are live locals.
    unsafe {
        gpu.device.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            },
            Some(&D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: width * 4,
                SysMemSlicePitch: 0,
            }),
            Some(&mut texture),
        )?;
        gpu.device
            .CreateShaderResourceView(texture.as_ref().unwrap(), None, Some(&mut view))?;
    }
    Ok(view.unwrap())
}

#[derive(Clone)]
pub(crate) struct Cursor {
    /// Lazily created D3D11 SRV (plus the raw `ID3D11Device` pointer it belongs to).
    /// D3D12 compute reads `pixels` directly and never pays D3D11 texture/SRV allocation
    /// or device lock contention on cursor shape updates.
    d3d11: std::sync::Arc<std::sync::OnceLock<(usize, ID3D11ShaderResourceView)>>,
    pub width: u32,
    pub height: u32,
    pub position: [i32; 2],
    /// The point that clicks, from the shape's top left.
    pub hotspot: [i32; 2],
    pub logic: bool,
    /// True when a non-logic (alpha) cursor bitmap is 100% transparent (`alpha == 0` everywhere),
    /// as engines like SDL, GLFW, Unity, Unreal, and Wine use to hide the OS pointer.
    pub all_transparent: bool,
    /// HDR cursor white level in nits when reported by IddCx (`QueryHardwareCursor3`),
    /// `None` when unspecified (falls back to the display's SDR white level).
    pub sdr_white_nits: Option<f32>,
    pub(crate) pixels: std::sync::Arc<[u8]>,
}
impl Cursor {
    #[cfg(test)]
    pub fn new(
        _gpu: &Device,
        info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
        bytes: &[u8],
    ) -> Result<Self> {
        let shape = decode(info, bytes)?;
        Ok(Self {
            hotspot: [info.HotSpot.x, info.HotSpot.y],
            ..Self::from_pixels(shape.width, shape.height, shape.logic, shape.pixels.into())
        })
    }
    /// Constructs a 1x1 white RGBA cursor for unit tests.
    #[cfg(test)]
    pub(crate) fn test_rgba(
        _gpu: &Device,
        position: [i32; 2],
        sdr_white_nits: Option<f32>,
    ) -> Result<Self> {
        let mut cursor = Self::from_pixels(1, 1, false, std::sync::Arc::from([255u8; 4]));
        cursor.position = position;
        cursor.sdr_white_nits = sdr_white_nits;
        Ok(cursor)
    }
    /// A decoded cursor shape ready for D3D12 compute; D3D11 texture upload is deferred
    /// until [`Self::d3d11_view`] is requested by the D3D11 fallback converter.
    fn from_pixels(width: u32, height: u32, logic: bool, pixels: std::sync::Arc<[u8]>) -> Self {
        let all_transparent = !logic && pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
        Self {
            d3d11: std::sync::Arc::new(std::sync::OnceLock::new()),
            width,
            height,
            position: [0; 2],
            hotspot: [0; 2],
            logic,
            all_transparent,
            sdr_white_nits: None,
            pixels,
        }
    }
    /// Returns the immutable D3D11 SRV on `gpu`, creating and caching it on first use.
    pub(crate) fn d3d11_view(&self, gpu: &Device) -> Result<ID3D11ShaderResourceView> {
        let device_ptr = windows::core::Interface::as_raw(&gpu.device) as usize;
        if let Some((cached_ptr, view)) = self.d3d11.get()
            && *cached_ptr == device_ptr
        {
            return Ok(view.clone());
        }
        let view = create_d3d11_view(gpu, self.width, self.height, &self.pixels)?;
        let _ = self.d3d11.set((device_ptr, view.clone()));
        Ok(view)
    }
    pub fn blend(&self, image: &mut crate::capture::Image) {
        use crate::capture::Pixel;
        let step = if image.pixel == Pixel::RgbaF16 { 8 } else { 4 };
        let white_scale = self.sdr_white_nits.unwrap_or(100.0) / 80.0;
        for y in 0..self.height as i32 {
            for x in 0..self.width as i32 {
                let (at_x, at_y) = (x + self.position[0], y + self.position[1]);
                if at_x < 0 || at_y < 0 || at_x >= image.width as i32 || at_y >= image.height as i32
                {
                    continue;
                }
                let c = &self.pixels[((y as u32 * self.width + x as u32) * 4) as usize..][..4];
                if c[3] == 0 {
                    continue;
                }
                let at = at_y as usize * image.stride + at_x as usize * step;
                let bytes = &mut image.bytes[at..at + step];
                if image.pixel == Pixel::Bgra8 {
                    for (dst, src) in bytes[..3].iter_mut().zip([c[2], c[1], c[0]]) {
                        *dst = if self.logic && c[3] == 128 {
                            *dst ^ src
                        } else {
                            ((u32::from(*dst) * (255 - u32::from(c[3]))
                                + u32::from(src) * u32::from(c[3])
                                + 127)
                                / 255) as u8
                        };
                    }
                } else {
                    let mut rgb = crate::color::pointer_read(bytes, image.pixel);
                    let alpha = f32::from(c[3]) / 255.;
                    for channel in 0..3 {
                        if self.logic && c[3] == 128 {
                            rgb[channel] = crate::color::pointer_linear_scaled(
                                (crate::color::pointer_srgb_scaled(rgb[channel], white_scale)
                                    * 255.)
                                    .round() as u8
                                    ^ c[channel],
                                white_scale,
                            );
                        } else {
                            rgb[channel] = rgb[channel] * (1. - alpha)
                                + crate::color::pointer_linear_scaled(c[channel], white_scale)
                                    * alpha;
                        }
                    }
                    crate::color::pointer_write(bytes, image.pixel, rgb);
                }
            }
        }
    }
}
#[derive(Default)]
pub(crate) struct State {
    cursor: Option<Cursor>,
    position: [i32; 2],
    visible: bool,
    sdr_white_nits: Option<f32>,
    shapes: ShapeCache<Cursor>,
    shape_device: usize,
    /// Reusable pointer-shape readback buffer to avoid per-shape heap churn on animated cursors.
    scratch: Vec<u8>,
}
/// The pointer as last reported, carried into a capture made after a
/// restart. Desktop Duplication reports a shape only when it changes, so a
/// new duplication would draw no pointer until the shape next changed. Holds
/// no GPU object: a restart replaces the device, and Windows keeps handing
/// out the old adapter while anything still holds the old device.
#[derive(Clone, Default)]
pub(crate) struct Carried {
    shape: Option<CarriedShape>,
    position: [i32; 2],
    visible: bool,
}
/// The last shape's pixels, without the GPU copy.
#[derive(Clone)]
struct CarriedShape {
    width: u32,
    height: u32,
    hotspot: [i32; 2],
    logic: bool,
    pixels: std::sync::Arc<[u8]>,
}
impl State {
    fn upload_shape(&mut self, gpu: &Device, shape: Shape, hotspot: [i32; 2]) -> Result<Cursor> {
        let device = windows::core::Interface::as_raw(&gpu.device) as usize;
        if self.shape_device != device {
            self.shapes.clear();
            self.shape_device = device;
        }
        if let Some(cursor) = self
            .shapes
            .get(shape.width, shape.height, shape.logic, &shape.pixels)
        {
            return Ok(Cursor { hotspot, ..cursor });
        }
        let cursor =
            Cursor::from_pixels(shape.width, shape.height, shape.logic, shape.pixels.into());
        self.shapes.insert(
            shape.width,
            shape.height,
            shape.logic,
            cursor.pixels.clone(),
            cursor.clone(),
        );
        Ok(Cursor { hotspot, ..cursor })
    }
    fn shape(
        &mut self,
        gpu: &Device,
        info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
        bytes: &[u8],
    ) -> Result<Cursor> {
        let shape = decode(info, bytes)?;
        let hotspot = [info.HotSpot.x, info.HotSpot.y];
        self.upload_shape(gpu, shape, hotspot)
    }
    pub fn carry(&self) -> Carried {
        Carried {
            shape: self.cursor.as_ref().map(|c| CarriedShape {
                width: c.width,
                height: c.height,
                hotspot: c.hotspot,
                logic: c.logic,
                pixels: c.pixels.clone(),
            }),
            position: self.position,
            visible: self.visible,
        }
    }
    /// Start from `carried` until the capture reports otherwise. Monitor-specific HDR cursor
    /// white level is intentionally not carried so switching between `idd-push` and `ddx`
    /// never leaks another display's white level.
    pub fn resume(&mut self, gpu: &Device, carried: Carried) -> Result<()> {
        if self.cursor.is_some() {
            return Ok(());
        }
        if let Some(shape) = carried.shape {
            self.cursor = Some(Cursor {
                hotspot: shape.hotspot,
                sdr_white_nits: None,
                ..Cursor::from_pixels(shape.width, shape.height, shape.logic, shape.pixels)
            });
            self.position = carried.position;
            self.visible = carried.visible;
            self.sdr_white_nits = None;
        }
        let _ = gpu;
        Ok(())
    }
    /// Update pointer state from a non-DXGI backend (`rubylight-vdisplay` hardware cursor).
    /// Return whether the pointer changed, independent of the driver's publication sequence.
    pub(crate) fn update_raw(
        &mut self,
        gpu: &Device,
        visible: bool,
        position: Option<[i32; 2]>,
        shape: Option<RawShape<'_>>,
        sdr_white_nits: Option<f32>,
    ) -> Result<bool> {
        let mut changed = self.visible != visible
            || position.is_some_and(|pos| pos != self.position)
            || self.sdr_white_nits != sdr_white_nits;
        if let Some((kind, width, raw_height, pitch, hotspot, bytes)) = shape {
            let decoded = decode_raw(kind, width, raw_height, pitch, bytes)?;
            let cursor = self.upload_shape(gpu, decoded, hotspot)?;
            // ShapeCache reuses pixels only for matching contents, dimensions and logic.
            // A new hotspot on the same bitmap still changes where the pointer clicks.
            changed |= self.cursor.as_ref().is_none_or(|old| {
                old.hotspot != hotspot || !std::sync::Arc::ptr_eq(&old.pixels, &cursor.pixels)
            });
            self.cursor = Some(cursor);
        }
        if let Some(pos) = position {
            self.position = pos;
        }
        self.visible = visible;
        self.sdr_white_nits = sdr_white_nits;
        Ok(changed)
    }
    /// Hide the pointer without losing cached GPU textures (used when hardware cursor
    /// separation deactivates so stale cursors cannot be drawn over software-composited frames).
    pub fn set_hidden(&mut self) {
        self.visible = false;
    }
    /// Clear any virtual-display HDR cursor white level override (used by DXGI updates).
    pub(crate) fn clear_sdr_white(&mut self) {
        self.sdr_white_nits = None;
        if let Some(cursor) = &mut self.cursor {
            cursor.sdr_white_nits = None;
        }
    }
    pub fn update(
        &mut self,
        gpu: &Device,
        duplicate: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
    ) -> Result<()> {
        // Desktop Duplication uses the display's own SDR white level; clear any virtual
        // display override that may have been set earlier.
        self.clear_sdr_white();
        if info.PointerShapeBufferSize > 0 {
            if info.PointerShapeBufferSize > 8 * 1024 * 1024 {
                bail!("desktop pointer buffer is too large");
            }
            let needed = info.PointerShapeBufferSize as usize;
            let mut scratch = std::mem::take(&mut self.scratch);
            if scratch.len() < needed {
                scratch.resize(needed, 0);
            }
            let bytes = &mut scratch[..needed];
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let mut required = 0;
            // SAFETY: `bytes` is writable for the length passed, and `required` and `shape` are
            // live locals.
            let got = unsafe {
                duplicate.GetFramePointerShape(
                    bytes.len() as u32,
                    bytes.as_mut_ptr().cast(),
                    &mut required,
                    &mut shape,
                )
            };
            let cursor = (|| -> Result<Cursor> {
                got?;
                let required = required as usize;
                if required > bytes.len() {
                    bail!("desktop pointer buffer changed size");
                }
                self.shape(gpu, &shape, &bytes[..required])
            })();
            self.scratch = scratch;
            self.cursor = Some(cursor?);
        }
        if info.LastMouseUpdateTime != 0 {
            self.position = [
                info.PointerPosition.Position.x,
                info.PointerPosition.Position.y,
            ];
            self.visible = info.PointerPosition.Visible.as_bool();
        }
        Ok(())
    }
    /// Whether the pointer is on screen: a visible, non-blank shape.
    pub fn shown(&self) -> bool {
        self.cursor
            .as_ref()
            .is_some_and(|cursor| self.visible && !cursor.all_transparent)
    }
    pub fn snapshot(&self) -> Option<Cursor> {
        self.cursor
            .as_ref()
            .filter(|cursor| self.visible && !cursor.all_transparent)
            .map(|cursor| Cursor {
                position: self.position,
                sdr_white_nits: self.sdr_white_nits,
                ..cursor.clone()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    #[test]
    #[ignore = "requires a D3D11 device"]
    fn a_restarted_capture_draws_the_last_pointer_until_duplication_reports_one() -> Result<()> {
        let _com = crate::capture::ComGuard::new()?;
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            Width: 2,
            Height: 2,
            Pitch: 8,
            HotSpot: windows::Win32::Foundation::POINT { x: 1, y: 0 },
        };
        let bytes: Vec<u8> = (0..16).collect();
        let carried = {
            let first = Device::new("")?;
            let mut state = State {
                cursor: Some(Cursor::new(&first, &info, &bytes)?),
                position: [10, 20],
                visible: true,
                ..Default::default()
            };
            let carried = state.carry();
            state.visible = false;
            assert!(state.carry().shape.is_some() && !state.carry().visible);
            carried
        };
        // A new device, as a capture restart makes.
        let second = Device::new("")?;
        let mut state = State::default();
        assert!(state.snapshot().is_none());
        state.resume(&second, carried.clone())?;
        let cursor = state
            .snapshot()
            .context("the carried pointer is not drawn")?;
        assert_eq!(
            (cursor.position, cursor.width, cursor.height, cursor.hotspot),
            ([10, 20], 2, 2, [1, 0])
        );
        assert_eq!(&cursor.pixels[..4], &[2, 1, 0, 3]);
        // A pointer the new duplication reported already is kept.
        let mut reported = State {
            cursor: Some(Cursor::new(&second, &info, &bytes)?),
            position: [1, 1],
            visible: true,
            ..Default::default()
        };
        reported.resume(&second, carried)?;
        assert_eq!(reported.snapshot().unwrap().position, [1, 1]);
        // A hidden pointer stays hidden.
        let mut hidden = State::default();
        hidden.resume(
            &second,
            Carried {
                visible: false,
                ..state.carry()
            },
        )?;
        assert!(hidden.snapshot().is_none());
        Ok(())
    }
    #[test]
    #[ignore = "requires D3D11 and D3D12 compute"]
    fn repeated_cursor_shapes_reuse_immutable_resources_on_both_gpu_paths() -> Result<()> {
        use windows::core::Interface;
        let _com = crate::capture::ComGuard::new()?;
        let gpu = Device::new("")?;
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            Width: 2,
            Height: 2,
            Pitch: 8,
            ..Default::default()
        };
        let mut state = State::default();
        let first = state.shape(&gpu, &info, &[0; 16])?;
        let second = state.shape(&gpu, &info, &[255; 16])?;
        let repeated = state.shape(&gpu, &info, &[0; 16])?;
        // D3D12 compute never allocates a D3D11 SRV until `d3d11_view` is requested.
        assert!(first.d3d11.get().is_none());
        let first_view = first.d3d11_view(&gpu)?;
        let repeated_view = repeated.d3d11_view(&gpu)?;
        let second_view = second.d3d11_view(&gpu)?;
        assert_eq!(first_view.as_raw(), repeated_view.as_raw());
        assert_ne!(first_view.as_raw(), second_view.as_raw());
        let compute = crate::compute::Compute::for_device(&gpu.device)?;
        let mut converter = crate::compute::Converter::new(compute, 64, 64, false)?;
        let a = converter.pointer(&first)?;
        let b = converter.pointer(&second)?;
        // A separately decoded cursor with the same pixels is also reused.
        let decoded = Cursor::new(&gpu, &info, &[0; 16])?;
        let c = converter.pointer(&decoded)?;
        assert_eq!(a.as_raw(), c.as_raw());
        assert_ne!(a.as_raw(), b.as_raw());
        let other_gpu = Device::new("")?;
        let moved = state.shape(&other_gpu, &info, &[0; 16])?;
        assert_ne!(first_view.as_raw(), moved.d3d11_view(&other_gpu)?.as_raw());
        Ok(())
    }
    #[test]
    fn a_new_hotspot_on_the_same_shape_preserves_the_last_valid_position() -> Result<()> {
        let gpu = Device::warp_for_test()?;
        let mut state = State::default();
        let pixels = [255; 8];
        let shape = |x| (RawShapeKind::Alpha, 2, 1, 8, [x, 0], pixels.as_slice());
        assert!(state.update_raw(&gpu, true, Some([5, 6]), Some(shape(0)), None)?);
        assert!(!state.update_raw(&gpu, true, None, Some(shape(0)), None)?);
        assert!(state.update_raw(&gpu, true, None, Some(shape(1)), None)?);
        let cursor = state
            .snapshot()
            .context("the visible pointer disappeared")?;
        assert_eq!(cursor.position, [5, 6]);
        assert_eq!(cursor.hotspot, [1, 0]);
        Ok(())
    }
    #[test]
    fn monochrome_pointer_preserves_transparency_replacement_and_inversion() -> Result<()> {
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            Width: 4,
            Height: 2,
            Pitch: 1,
            ..Default::default()
        };
        let shape = decode(&info, &[0b00110000, 0b01010000])?;
        assert!(shape.logic);
        assert_eq!(shape.height, 1);
        assert_eq!(
            shape.pixels,
            [
                0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 128
            ]
        );
        assert!(decode(&info, &[0]).is_err());
        Ok(())
    }
    #[test]
    fn color_and_masked_shapes_keep_row_pitch_and_bgra_order() -> Result<()> {
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            Width: 1,
            Height: 2,
            Pitch: 8,
            ..Default::default()
        };
        let data = [1, 2, 3, 255, 0, 0, 0, 0, 4, 5, 6, 0, 0, 0, 0, 0];
        assert_eq!(decode(&info, &data)?.pixels, [3, 2, 1, 255, 6, 5, 4, 0]);
        info.Type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32;
        assert_eq!(decode(&info, &data)?.pixels, [3, 2, 1, 128, 6, 5, 4, 255]);
        info.Pitch = 3;
        assert!(decode(&info, &data).is_err());
        Ok(())
    }
    #[test]
    fn decode_raw_matches_dxgi_formats_for_vdisplay_hardware_cursor() -> Result<()> {
        let data = [1, 2, 3, 255, 0, 0, 0, 0, 4, 5, 6, 0, 0, 0, 0, 0];
        let alpha = decode_raw(RawShapeKind::Alpha, 1, 2, 8, &data)?;
        assert!(!alpha.logic);
        assert_eq!(alpha.pixels, [3, 2, 1, 255, 6, 5, 4, 0]);
        let masked = decode_raw(RawShapeKind::MaskedColor, 1, 2, 8, &data)?;
        assert!(masked.logic);
        assert_eq!(masked.pixels, [3, 2, 1, 128, 6, 5, 4, 255]);
        let mono = decode_raw(RawShapeKind::Monochrome, 4, 2, 1, &[0b00110000, 0b01010000])?;
        assert!(mono.logic);
        assert_eq!(mono.height, 1);
        assert_eq!(
            mono.pixels,
            [
                0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 128
            ]
        );
        Ok(())
    }
    #[test]
    fn clear_sdr_white_resets_virtual_display_override_and_carry_omits_it() {
        let mut state = State {
            position: [12, 34],
            visible: true,
            sdr_white_nits: Some(240.0),
            ..Default::default()
        };
        let carried = state.carry();
        assert_eq!(carried.position, [12, 34]);
        assert!(carried.visible);
        state.clear_sdr_white();
        assert_eq!(state.sdr_white_nits, None);
    }
}
