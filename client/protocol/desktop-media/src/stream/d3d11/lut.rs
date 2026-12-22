//! Dedicated Direct3D 11 3D LUT color-calibration pass (`Nightjar #356`).
//!
//! Uses a native `ID3D11Texture3D` (`DXGI_FORMAT_R16G16B16A16_FLOAT`) and an explicit
//! `D3D11_SRV_DIMENSION_TEXTURE3D` shader resource view with a 64-byte dynamic constant buffer,
//! recorded on a deferred context so SDL3's cached immediate-context state is preserved intact.
//! Never passes a 3D LUT through `d3d11::Filter::bind`, which only accepts 2D textures.

use std::ffi::c_void;

use nightjar_policy::color_lut::ParsedLut;
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE3D,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
use windows::core::{Interface, s};

use super::super::lut::LutUniforms;
use super::{compile, create_dynamic_cb, write_cb};

const LUT3D_HLSL: &[u8] = include_bytes!("../../lut3d.hlsl");

/// Direct3D 11 3D LUT pass holding the immutable `RGBA16F` 3D texture, explicit 3D SRV, compiled
/// shaders, linear clamp sampler, 64-byte dynamic constant buffer, and per-texture view caches.
pub struct LutPass {
    device_ptr: usize,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    deferred: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    constants: [Option<ID3D11Buffer>; 1],
    sampler: [Option<ID3D11SamplerState>; 1],
    _lut_texture: ID3D11Texture3D,
    lut_srv: ID3D11ShaderResourceView,
    cached_src: Option<(usize, ID3D11ShaderResourceView)>,
    cached_dst: Option<(usize, ID3D11RenderTargetView, (u32, u32))>,
}

impl LutPass {
    /// Compiles the D3D11 vertex and pixel entrypoints of `lut3d.hlsl` for probe / test checks.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn compiles() -> Result<(), String> {
        // SAFETY: Static HLSL source and NUL-terminated entrypoint/profile strings.
        unsafe {
            compile(LUT3D_HLSL, s!("vertex"), s!("vs_5_0"))
                .map_err(|e| format!("lut3d vertex shader failed to compile: {e}"))?;
            compile(LUT3D_HLSL, s!("fragment"), s!("ps_5_0"))
                .map_err(|e| format!("lut3d pixel shader failed to compile: {e}"))?;
        }
        Ok(())
    }

    /// Creates a D3D11 3D LUT pass on the `ID3D11Device` pointed to by `raw_device` and uploads
    /// `lut`'s `RGBA16F` payload into an immutable `ID3D11Texture3D`.
    ///
    /// # Safety
    /// `raw_device` must be a live `ID3D11Device` pointer belonging to the calling thread's
    /// SDL Direct3D 11 renderer.
    pub unsafe fn new(raw_device: *mut c_void, lut: &ParsedLut) -> Result<Self, String> {
        if raw_device.is_null() {
            return Err("D3D11 device pointer is null".to_owned());
        }
        validate_lut_payload(lut)?;

        // SAFETY: Caller guarantees `raw_device` is a live `ID3D11Device` on the presenting thread.
        unsafe {
            let device = ID3D11Device::from_raw_borrowed(&raw_device)
                .ok_or_else(|| windows::core::Error::from(E_POINTER).to_string())?
                .clone();
            let context = device
                .GetImmediateContext()
                .map_err(|e| format!("cannot get D3D11 immediate context: {e}"))?;
            let mut deferred = None;
            device
                .CreateDeferredContext(0, Some(&mut deferred))
                .map_err(|e| format!("cannot create D3D11 deferred context: {e}"))?;
            let deferred = deferred.ok_or_else(|| "no D3D11 deferred context".to_owned())?;

            let vs_blob = compile(LUT3D_HLSL, s!("vertex"), s!("vs_5_0"))
                .map_err(|e| format!("lut3d vertex shader compile failed: {e}"))?;
            let mut vertex = None;
            device
                .CreateVertexShader(
                    std::slice::from_raw_parts(
                        vs_blob.GetBufferPointer().cast(),
                        vs_blob.GetBufferSize(),
                    ),
                    None,
                    Some(&mut vertex),
                )
                .map_err(|e| format!("cannot create lut3d vertex shader: {e}"))?;
            let vertex = vertex.ok_or_else(|| "no lut3d vertex shader".to_owned())?;

            let ps_blob = compile(LUT3D_HLSL, s!("fragment"), s!("ps_5_0"))
                .map_err(|e| format!("lut3d pixel shader compile failed: {e}"))?;
            let mut fragment = None;
            device
                .CreatePixelShader(
                    std::slice::from_raw_parts(
                        ps_blob.GetBufferPointer().cast(),
                        ps_blob.GetBufferSize(),
                    ),
                    None,
                    Some(&mut fragment),
                )
                .map_err(|e| format!("cannot create lut3d pixel shader: {e}"))?;
            let fragment = fragment.ok_or_else(|| "no lut3d pixel shader".to_owned())?;

            let cb = create_dynamic_cb(&device, std::mem::size_of::<LutUniforms>() as u32)
                .map_err(|e| format!("cannot create lut3d constant buffer: {e}"))?;

            let mut sampler = None;
            device
                .CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    },
                    Some(&mut sampler),
                )
                .map_err(|e| format!("cannot create lut3d sampler: {e}"))?;

            let (lut_texture, lut_srv) = create_lut_texture_3d(&device, lut)?;

            Ok(Self {
                device_ptr: raw_device as usize,
                device,
                context,
                deferred,
                vertex,
                fragment,
                constants: [Some(cb)],
                sampler: [sampler],
                _lut_texture: lut_texture,
                lut_srv,
                cached_src: None,
                cached_dst: None,
            })
        }
    }

    /// True when this pass was built on the same live `ID3D11Device` pointer.
    pub fn matches_device(&self, raw_device: *mut c_void) -> bool {
        !raw_device.is_null() && self.device_ptr == raw_device as usize
    }

    /// Replaces the uploaded 3D LUT texture and 3D SRV in place on the existing D3D11 device,
    /// avoiding shader recompilation when switching slots or displays.
    pub fn upload(&mut self, lut: &ParsedLut) -> Result<(), String> {
        // SAFETY: `self.device` is live on the presenting thread.
        let (tex, srv) = unsafe { create_lut_texture_3d(&self.device, lut)? };
        self._lut_texture = tex;
        self.lut_srv = srv;
        Ok(())
    }

    /// Releases cached 2D source/destination views (must be called before destroying pooled
    /// intermediate `SDL_Texture`s).
    pub fn clear_views(&mut self) {
        self.cached_src = None;
        self.cached_dst = None;
    }

    /// Runs the 3D LUT shader from `src_tex` (an `ID3D11Texture2D` SRV-capable RGB texture) into
    /// `dst_tex` (an `ID3D11Texture2D` render-target texture) using `uniforms`.
    ///
    /// Caller must flush SDL's command queue (`SDL_FlushRenderer`) before calling so `src_tex`
    /// contains the latest rendered picture.
    ///
    /// # Safety
    /// `src_tex` and `dst_tex` must be live, distinct `ID3D11Texture2D` pointers on `self.device`.
    pub unsafe fn draw(
        &mut self,
        src_tex: *mut c_void,
        dst_tex: *mut c_void,
        uniforms: &LutUniforms,
    ) -> Result<(), String> {
        if src_tex.is_null() || dst_tex.is_null() || src_tex == dst_tex {
            return Err("invalid D3D11 LUT source or destination texture".to_owned());
        }
        // SAFETY: Caller guarantees `src_tex` and `dst_tex` are live textures on `self.device`.
        unsafe {
            let src_key = src_tex as usize;
            if self.cached_src.as_ref().is_none_or(|(k, _)| *k != src_key) {
                let tex = ID3D11Texture2D::from_raw_borrowed(&src_tex)
                    .ok_or_else(|| "missing D3D11 source texture".to_owned())?;
                let mut srv = None;
                self.device
                    .CreateShaderResourceView(tex, None, Some(&mut srv))
                    .map_err(|e| format!("cannot create D3D11 LUT source SRV: {e}"))?;
                self.cached_src = Some((src_key, srv.ok_or("no D3D11 source SRV")?));
            }
            let dst_key = dst_tex as usize;
            if self
                .cached_dst
                .as_ref()
                .is_none_or(|(k, _, _)| *k != dst_key)
            {
                let tex = ID3D11Texture2D::from_raw_borrowed(&dst_tex)
                    .ok_or_else(|| "missing D3D11 destination texture".to_owned())?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                let mut rtv = None;
                self.device
                    .CreateRenderTargetView(tex, None, Some(&mut rtv))
                    .map_err(|e| format!("cannot create D3D11 LUT target RTV: {e}"))?;
                self.cached_dst = Some((
                    dst_key,
                    rtv.ok_or("no D3D11 target RTV")?,
                    (desc.Width, desc.Height),
                ));
            }

            let src_srv = self.cached_src.as_ref().expect("created above").1.clone();
            let (_, ref dst_rtv, size) = *self.cached_dst.as_ref().expect("created above");
            if size.0 == 0 || size.1 == 0 {
                return Ok(());
            }

            let c = &self.deferred;
            c.ClearState();
            let cb = self.constants[0].as_ref().expect("cb created in new");
            if let Err(e) = write_cb(c, cb, uniforms) {
                c.ClearState();
                return Err(format!("cannot update D3D11 LUT constant buffer: {e}"));
            }
            let clear_srvs: [Option<ID3D11ShaderResourceView>; 2] = [None, None];
            c.PSSetShaderResources(0, Some(&clear_srvs));
            c.OMSetRenderTargets(Some(&[Some(dst_rtv.clone())]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: size.0 as f32,
                Height: size.1 as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vertex, None);
            c.PSSetShader(&self.fragment, None);
            c.PSSetShaderResources(0, Some(&[Some(src_srv), Some(self.lut_srv.clone())]));
            c.PSSetSamplers(0, Some(&[self.sampler[0].clone(), self.sampler[0].clone()]));
            c.PSSetConstantBuffers(0, Some(&self.constants));
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&clear_srvs));
            c.OMSetRenderTargets(Some(&[None]), None);
            let mut commands = None;
            if let Err(e) = c.FinishCommandList(false, Some(&mut commands)) {
                c.ClearState();
                return Err(format!("cannot record D3D11 LUT command list: {e}"));
            }
            let commands = commands.ok_or_else(|| "no D3D11 LUT command list".to_owned())?;
            self.context.ExecuteCommandList(&commands, true);
            Ok(())
        }
    }
}

/// Validates `ParsedLut` dimension bounds (`2..=65`), checked row/slice pitches, and exact
/// `RGBA16F` payload byte length before handing a pointer to `ID3D11Device::CreateTexture3D`.
fn validate_lut_payload(lut: &ParsedLut) -> Result<(u32, u32, u32), String> {
    let n = lut.size;
    if !(nightjar_policy::color_lut::MIN_LUT_SIZE..=nightjar_policy::color_lut::MAX_LUT_SIZE)
        .contains(&n)
    {
        return Err(format!("3D LUT size {n} out of supported range"));
    }
    let row_pitch = n
        .checked_mul(8)
        .ok_or_else(|| "3D LUT row pitch overflow".to_owned())?;
    let slice_pitch = row_pitch
        .checked_mul(n)
        .ok_or_else(|| "3D LUT slice pitch overflow".to_owned())?;
    let expected_bytes = (slice_pitch as usize)
        .checked_mul(n as usize)
        .ok_or_else(|| "3D LUT total size overflow".to_owned())?;
    if lut.rgba16f.len() != expected_bytes {
        return Err(format!(
            "3D LUT RGBA16F payload size mismatch: expected {expected_bytes} bytes, got {}",
            lut.rgba16f.len()
        ));
    }
    Ok((n, row_pitch, slice_pitch))
}

unsafe fn create_lut_texture_3d(
    device: &ID3D11Device,
    lut: &ParsedLut,
) -> Result<(ID3D11Texture3D, ID3D11ShaderResourceView), String> {
    let (n, row_pitch, slice_pitch) = validate_lut_payload(lut)?;
    let desc = D3D11_TEXTURE3D_DESC {
        Width: n,
        Height: n,
        Depth: n,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: lut.rgba16f.as_ptr().cast(),
        SysMemPitch: row_pitch,
        SysMemSlicePitch: slice_pitch,
    };
    let mut texture = None;
    // SAFETY: Caller guarantees `device` is live and `lut.rgba16f` has `8 * n^3` bytes.
    unsafe {
        device
            .CreateTexture3D(&desc, Some(&init), Some(&mut texture))
            .map_err(|e| format!("cannot create D3D11 3D LUT texture ({n}x{n}x{n}): {e}"))?;
        let texture = texture.ok_or_else(|| "no D3D11 3D LUT texture".to_owned())?;
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE3D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture3D: D3D11_TEX3D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv = None;
        device
            .CreateShaderResourceView(&texture, Some(&srv_desc), Some(&mut srv))
            .map_err(|e| format!("cannot create D3D11 3D LUT SRV: {e}"))?;
        let srv = srv.ok_or_else(|| "no D3D11 3D LUT SRV".to_owned())?;
        Ok((texture, srv))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lut3d_hlsl_compiles_for_d3d11() {
        LutPass::compiles().expect("lut3d.hlsl must compile for D3D11 vs_5_0 and ps_5_0");
    }

    #[test]
    fn validate_lut_payload_rejects_out_of_range_and_undersized_buffers() {
        let valid = ParsedLut {
            title: None,
            size: 2,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            rgba16f: vec![0u8; 2 * 2 * 2 * 8],
        };
        assert_eq!(validate_lut_payload(&valid).unwrap(), (2, 16, 32));

        let undersized = ParsedLut {
            size: 65,
            rgba16f: vec![0u8; 64],
            ..valid.clone()
        };
        assert!(validate_lut_payload(&undersized).is_err());

        for bad_size in [0u32, 1, 66] {
            let bad = ParsedLut {
                size: bad_size,
                rgba16f: vec![0u8; (bad_size as usize).pow(3) * 8],
                ..valid.clone()
            };
            assert!(
                validate_lut_payload(&bad).is_err(),
                "size {bad_size} must fail"
            );
        }
    }
}
