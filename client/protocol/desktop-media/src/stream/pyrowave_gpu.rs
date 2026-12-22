//! GPU wavelet reconstruction shader pipeline and probe for PyroWave frames.

use super::stage_times::Stages;
use super::upscale::Pass;
use sdl3_sys::everything::*;
use std::ptr;
use std::time::Instant;

/// The presenter's stages of a PyroWave picture (`Reconstruction::draw_timed`).
pub const UPLOAD_AND_PASSES: [&str; 2] = ["upload", "passes"];
pub const UPLOAD: usize = 0;
pub const PASSES: usize = 1;

pub fn probe(renderer: *mut SDL_Renderer, ten_bit: bool) -> Result<(), String> {
    let data: &[u8] = if ten_bit {
        include_bytes!("../../tests/fixtures/pyrowave-420-10.bin")
    } else {
        include_bytes!("../../tests/fixtures/pyrowave-420-8.bin")
    };
    let mut decoder = super::pyrowave::Decoder::new(132, 98, false)?;
    decoder.coefficients(data)?;
    let frame = decoder.coefficient_frame()?;
    unsafe {
        let target = SDL_CreateTexture(
            renderer,
            SDL_PIXELFORMAT_RGBA64_FLOAT,
            SDL_TEXTUREACCESS_TARGET,
            132,
            98,
        );
        if target.is_null() {
            return Err(crate::sdl::error());
        }
        let gpu = Reconstruction::new(
            renderer,
            target,
            [
                132,
                98,
                160,
                128,
                0,
                0,
                5 | (u32::from(ten_bit) << 4),
                1.0f32.to_bits(),
            ],
        );
        let mut ok = gpu
            .as_ref()
            .is_some_and(|gpu| gpu.draw(renderer, target, &frame));
        let previous = SDL_GetRenderTarget(renderer);
        if ok && SDL_SetRenderTarget(renderer, target) {
            let readback = SDL_RenderReadPixels(renderer, ptr::null());
            ok = !readback.is_null();
            if ok {
                SDL_DestroySurface(readback);
            }
        } else {
            ok = false;
        }
        SDL_SetRenderTarget(renderer, previous);
        drop(gpu);
        SDL_DestroyTexture(target);
        if ok {
            Ok(())
        } else {
            Err(format!(
                "Wavelet shaders unavailable: {}",
                crate::sdl::error()
            ))
        }
    }
}

/// One step of the 11-pass wavelet reconstruction: the two middle passes at each level
/// (vertical then horizontal, alternating the two intermediate textures) and the final pass
/// into the target. Pure so the table can be tested without a GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) level: u32,
    pub(super) pass: usize,
    pub(super) uniforms: [u32; 8],
    pub(super) area: Option<(u32, u32)>,
}

impl Step {
    pub(super) fn input_texture(&self) -> usize {
        usize::from(self.pass == 1)
    }

    /// The intermediate texture written, or `None` for the final target.
    pub(super) fn target_texture(&self) -> Option<usize> {
        match self.pass {
            0 => Some(1),
            1 => Some(0),
            _ => None,
        }
    }
}

pub(super) fn reconstruction_steps(parameters: [u32; 8]) -> [Step; 11] {
    let initial = Step {
        level: 0,
        pass: 0,
        uniforms: [0; 8],
        area: None,
    };
    let mut steps = [initial; 11];
    let mut index = 0;
    for level in (0..5).rev() {
        for pass in 0..2 {
            let mut uniforms = parameters;
            uniforms[4] = level;
            uniforms[5] = pass as u32;
            steps[index] = Step {
                level,
                pass,
                uniforms,
                area: Some((parameters[2] >> level, parameters[3] >> level)),
            };
            index += 1;
        }
    }
    let mut uniforms = parameters;
    uniforms[4] = 0;
    uniforms[5] = 2;
    steps[10] = Step {
        level: 0,
        pass: 2,
        uniforms,
        area: None,
    };
    steps
}

/// Validates that `info` is a PyroWave coefficient frame of the reconstruction's padded
/// dimensions, with a non-null source pointer and a row pitch covering a full row. Pure so the
/// checks can be tested without a GPU.
fn validate_wavelet_frame(
    info: &crate::media::FrameInfo,
    width: usize,
    height: usize,
) -> Result<(), &'static str> {
    if info.kind != crate::media::FRAME_WAVELET {
        return Err("not a PyroWave coefficient frame");
    }
    if width == 0 || height == 0 {
        return Err("wavelet frame dimensions are zero");
    }
    if info.width < 0
        || info.height < 0
        || info.width as usize != width
        || info.height as usize != height
    {
        return Err("wavelet frame size does not match the reconstruction");
    }
    let row_bytes = width.checked_mul(8).ok_or("wavelet row size overflow")?;
    let pitch = info.linesize[0];
    if pitch < 0 || (pitch as usize) < row_bytes {
        return Err("wavelet frame pitch is too small");
    }
    if info.data[0].is_null() {
        return Err("wavelet frame source pointer is null");
    }
    Ok(())
}

pub struct Reconstruction {
    #[cfg(windows)]
    native: Option<super::d3d11::Filter>,
    passes: Vec<Pass>,
    textures: [*mut SDL_Texture; 2],
    parameters: [u32; 8],
    device: *mut SDL_GPUDevice,
    /// Borrowed from the SDL textures (`SDL_PROP_TEXTURE_GPU_TEXTURE_POINTER`): null when not an
    /// SDL GPU renderer, falling back to `SDL_UpdateTexture`.
    gpu_textures: [*mut SDL_GPUTexture; 2],
    transfer: *mut SDL_GPUTransferBuffer,
    /// Immutable per-step states (uniforms written once); null entries fall back to
    /// `Pass::draw_flushed`.
    step_states: [*mut SDL_GPURenderState; 11],
    /// Tests: upload the frame to both textures, as before the single upload.
    #[cfg(test)]
    upload_both: bool,
}

impl Reconstruction {
    pub fn new(
        renderer: *mut SDL_Renderer,
        target: *mut SDL_Texture,
        parameters: [u32; 8],
    ) -> Option<Self> {
        let mut result = Self {
            #[cfg(windows)]
            native: None,
            passes: Vec::new(),
            textures: [ptr::null_mut(); 2],
            parameters,
            device: ptr::null_mut(),
            gpu_textures: [ptr::null_mut(); 2],
            transfer: ptr::null_mut(),
            step_states: [ptr::null_mut(); 11],
            #[cfg(test)]
            upload_both: false,
        };
        unsafe {
            for texture in &mut result.textures {
                *texture = SDL_CreateTexture(
                    renderer,
                    SDL_PIXELFORMAT_RGBA64_FLOAT,
                    SDL_TEXTUREACCESS_TARGET,
                    parameters[2] as i32,
                    parameters[3] as i32,
                );
                if texture.is_null() {
                    return None;
                }
                SDL_SetTextureBlendMode(*texture, SDL_BLENDMODE_NONE);
                SDL_SetTextureScaleMode(*texture, SDL_SCALEMODE_LINEAR);
            }
            let pairs = [
                (result.textures[0], result.textures[1]),
                (result.textures[1], result.textures[0]),
                (result.textures[0], target),
            ];
            #[cfg(windows)]
            {
                let d3d = |t: *mut SDL_Texture| {
                    SDL_GetPointerProperty(
                        SDL_GetTextureProperties(t),
                        SDL_PROP_TEXTURE_D3D11_TEXTURE_POINTER,
                        ptr::null_mut(),
                    )
                };
                let raw = [
                    d3d(result.textures[0]),
                    d3d(result.textures[1]),
                    d3d(target),
                ];
                if raw.iter().all(|p| !p.is_null()) {
                    let built = (|| -> windows::core::Result<super::d3d11::Filter> {
                        let mut filter = super::d3d11::Filter::compiled(
                            raw[2],
                            super::shader::Shader::Wavelet.filter_hlsl(),
                        )?;
                        filter.bind(&[raw[0]], raw[1])?;
                        filter.bind(&[raw[1]], raw[0])?;
                        filter.bind(&[raw[0]], raw[2])?;
                        Ok(filter)
                    })();
                    result.native = built
                        .map_err(|e| eprintln!("nightjar: GPU wavelet filter: {e}"))
                        .ok();
                    return result.native.is_some().then_some(result);
                }
            }
            for (input, output) in pairs {
                result.passes.push(Pass::new(
                    renderer,
                    input,
                    output,
                    super::shader::Shader::Wavelet,
                )?);
            }
            let device =
                crate::sdl::renderer_pointer(renderer, SDL_PROP_RENDERER_GPU_DEVICE_POINTER)
                    .cast::<SDL_GPUDevice>();
            let gpu_textures = result.textures.map(|texture| {
                SDL_GetPointerProperty(
                    SDL_GetTextureProperties(texture),
                    SDL_PROP_TEXTURE_GPU_TEXTURE_POINTER,
                    ptr::null_mut(),
                )
                .cast::<SDL_GPUTexture>()
            });
            if !device.is_null() && gpu_textures.iter().all(|texture| !texture.is_null()) {
                let bytes = (parameters[2] as usize)
                    .checked_mul(parameters[3] as usize)
                    .and_then(|pixels| pixels.checked_mul(8))
                    .and_then(|bytes| u32::try_from(bytes).ok());
                if let Some(bytes) = bytes {
                    let transfer = SDL_CreateGPUTransferBuffer(
                        device,
                        &SDL_GPUTransferBufferCreateInfo {
                            usage: SDL_GPU_TRANSFERBUFFERUSAGE_UPLOAD,
                            size: bytes,
                            ..Default::default()
                        },
                    );
                    if !transfer.is_null() {
                        result.device = device;
                        result.gpu_textures = gpu_textures;
                        result.transfer = transfer;
                    }
                }
            }
            let steps = reconstruction_steps(parameters);
            let mut states = [ptr::null_mut(); 11];
            let mut states_ok = true;
            for (index, step) in steps.iter().enumerate() {
                let state = result.passes[step.pass].new_state(renderer, &step.uniforms);
                if state.is_null() {
                    states_ok = false;
                    break;
                }
                states[index] = state;
            }
            if states_ok {
                result.step_states = states;
            } else {
                for state in states {
                    if !state.is_null() {
                        SDL_DestroyGPURenderState(state);
                    }
                }
            }
        }
        Some(result)
    }

    /// Uploads `frame` into `gpu_texture` through the persistent transfer buffer (cycling the
    /// buffer and texture so in-flight frames are not overwritten). `renderer` was flushed before.
    unsafe fn upload_texture(
        &self,
        gpu_texture: *mut SDL_GPUTexture,
        frame: &crate::media::Frame,
    ) -> bool {
        let info = frame.info();
        let (width, height) = (self.parameters[2] as usize, self.parameters[3] as usize);
        if validate_wavelet_frame(&info, width, height).is_err() {
            return false;
        }
        let row_bytes = width * 8;
        let source = info.data[0].cast::<u8>().cast_const();
        // SAFETY: caller guarantees the device, transfer buffer, and texture are live on this
        // thread; the mapped range is the transfer buffer's full `parameters[2]*parameters[3]*8`.
        unsafe {
            let mapped = SDL_MapGPUTransferBuffer(self.device, self.transfer, true).cast::<u8>();
            if mapped.is_null() {
                return false;
            }
            let pitch = info.linesize[0] as usize;
            if pitch == row_bytes {
                ptr::copy_nonoverlapping(source, mapped, row_bytes * height);
            } else {
                for y in 0..height {
                    ptr::copy_nonoverlapping(
                        source.add(y * pitch),
                        mapped.add(y * row_bytes),
                        row_bytes,
                    );
                }
            }
            SDL_UnmapGPUTransferBuffer(self.device, self.transfer);
            let commands = SDL_AcquireGPUCommandBuffer(self.device);
            if commands.is_null() {
                return false;
            }
            let copy = SDL_BeginGPUCopyPass(commands);
            SDL_UploadToGPUTexture(
                copy,
                &SDL_GPUTextureTransferInfo {
                    transfer_buffer: self.transfer,
                    offset: 0,
                    pixels_per_row: width as u32,
                    rows_per_layer: height as u32,
                },
                &SDL_GPUTextureRegion {
                    texture: gpu_texture,
                    w: width as u32,
                    h: height as u32,
                    d: 1,
                    ..Default::default()
                },
                true,
            );
            SDL_EndGPUCopyPass(copy);
            SDL_SubmitGPUCommandBuffer(commands)
        }
    }

    pub fn draw(
        &self,
        renderer: *mut SDL_Renderer,
        target: *mut SDL_Texture,
        frame: &crate::media::Frame,
    ) -> bool {
        self.draw_timed(renderer, target, frame, &mut Stages::new(UPLOAD_AND_PASSES))
    }

    /// Draws the frame and adds the CPU time of the upload and of submitting the passes to
    /// `stages` (the GPU runs on after the submit returns).
    pub fn draw_timed(
        &self,
        renderer: *mut SDL_Renderer,
        target: *mut SDL_Texture,
        frame: &crate::media::Frame,
        stages: &mut Stages<2>,
    ) -> bool {
        let info = frame.info();
        if validate_wavelet_frame(
            &info,
            self.parameters[2] as usize,
            self.parameters[3] as usize,
        )
        .is_err()
        {
            return false;
        }
        #[cfg(windows)]
        let mut parameters = self.parameters;
        unsafe {
            // Only the first texture needs the frame: the vertical pass of each level writes the
            // second one's active rectangle before the horizontal pass reads it, and the final
            // pass reads the first. Each pass writes only its active rectangle, which keeps the
            // untouched frequency bands in place instead of copying the whole picture ten times.
            let step = Instant::now();
            #[cfg(test)]
            let uploads = if self.upload_both { 2 } else { 1 };
            #[cfg(not(test))]
            let uploads = 1;
            let gpu_upload = !self.transfer.is_null()
                && !self.device.is_null()
                && self.gpu_textures[..uploads]
                    .iter()
                    .all(|texture| !texture.is_null());
            if gpu_upload && !SDL_FlushRenderer(renderer) {
                return false;
            }
            for index in 0..uploads {
                if gpu_upload {
                    if !self.upload_texture(self.gpu_textures[index], frame) {
                        return false;
                    }
                } else if !SDL_UpdateTexture(
                    self.textures[index],
                    ptr::null(),
                    info.data[0].cast(),
                    info.linesize[0],
                ) {
                    return false;
                }
            }
            let step = stages.lap(UPLOAD, step);
            if !SDL_FlushRenderer(renderer) {
                return false;
            }
            #[cfg(windows)]
            if let Some(native) = &self.native {
                let mut steps = [(0usize, [0u32; 8], None); 11];
                let mut i = 0;
                for level in (0..5).rev() {
                    parameters[4] = level;
                    for pass in 0..2 {
                        parameters[5] = pass as u32;
                        steps[i] = (
                            pass,
                            parameters,
                            Some((parameters[2] >> level, parameters[3] >> level)),
                        );
                        i += 1;
                    }
                }
                parameters[5] = 2;
                steps[10] = (2, parameters, None);
                let ok = native.draw_batch(&steps);
                stages.add(PASSES, step);
                return ok;
            }
            let reconstruction = reconstruction_steps(self.parameters);
            for (index, plan) in reconstruction.iter().enumerate() {
                let input = self.textures[plan.input_texture()];
                let output = plan
                    .target_texture()
                    .map_or(target, |slot| self.textures[slot]);
                let pass = &self.passes[plan.pass];
                let state = self.step_states[index];
                let ok = if state.is_null() {
                    pass.draw_flushed(renderer, input, output, &plan.uniforms, plan.area)
                } else {
                    pass.draw_state_flushed(renderer, input, output, state, plan.area)
                };
                if !ok {
                    return false;
                }
            }
            stages.add(PASSES, step);
            true
        }
    }
}

impl Drop for Reconstruction {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            self.native = None;
        }
        unsafe {
            for state in self.step_states {
                if !state.is_null() {
                    SDL_DestroyGPURenderState(state);
                }
            }
            self.passes.clear();
            if !self.transfer.is_null() {
                SDL_ReleaseGPUTransferBuffer(self.device, self.transfer);
            }
            for texture in self.textures {
                if !texture.is_null() {
                    SDL_DestroyTexture(texture);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wavelet_info(width: i32, height: i32) -> crate::media::FrameInfo {
        crate::media::FrameInfo {
            width,
            height,
            kind: crate::media::FRAME_WAVELET,
            ten_bit: 0,
            pts: 0,
            data: [
                std::ptr::NonNull::<u8>::dangling().as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            linesize: [width * 8, 0, 0],
            color_space: 0,
            color_range: 0,
            color_trc: 0,
            centred_chroma: false,
        }
    }

    #[test]
    fn validate_wavelet_frame_accepts_matching_frames_and_rejects_mismatches() {
        let (width, height) = (160usize, 128usize);
        let valid = wavelet_info(width as i32, height as i32);
        assert!(validate_wavelet_frame(&valid, width, height).is_ok());

        // A shorter or narrower frame must not be uploaded with the reconstruction's padded size.
        let shorter = wavelet_info(width as i32, (height - 32) as i32);
        assert!(validate_wavelet_frame(&shorter, width, height).is_err());
        let narrower = wavelet_info((width - 32) as i32, height as i32);
        assert!(validate_wavelet_frame(&narrower, width, height).is_err());

        // Only PyroWave coefficient frames may go through the wavelet uploader.
        let mut other_kind = valid;
        other_kind.kind = crate::media::FRAME_NV12;
        assert!(validate_wavelet_frame(&other_kind, width, height).is_err());

        // The row pitch must be non-negative and cover every pixel of a row.
        let mut small_pitch = valid;
        small_pitch.linesize[0] = (width * 8 - 1) as i32;
        assert!(validate_wavelet_frame(&small_pitch, width, height).is_err());
        let mut negative_pitch = valid;
        negative_pitch.linesize[0] = -1;
        assert!(validate_wavelet_frame(&negative_pitch, width, height).is_err());

        // A null source pointer is refused before either upload path reads from it.
        let mut null_source = valid;
        null_source.data[0] = ptr::null_mut();
        assert!(validate_wavelet_frame(&null_source, width, height).is_err());
    }

    /// The SHA-256 of `bytes` as lowercase hex.
    fn sha256(bytes: &[u8]) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The Linux presenter's `pyrowave-planes.spv` is built by hand from `pyrowave.hlsl` and the
    /// `frame_warp.hlsl` it includes (docs/pyrowave-decode.md): a shader change without the
    /// module regenerated fails here, as does a module replaced without its stamp. The stamp
    /// holds the three hashes.
    #[test]
    fn reconstruction_steps_cover_levels_passes_areas_and_alternating_textures() {
        let parameters = [132, 98, 160, 128, 0, 0, 5 | (1 << 4), 1.0f32.to_bits()];
        let steps = reconstruction_steps(parameters);
        for (index, step) in steps[..10].iter().enumerate() {
            let level = 4 - (index / 2) as u32;
            let pass = index % 2;
            assert_eq!(step.level, level, "step {index}");
            assert_eq!(step.pass, pass, "step {index}");
            assert_eq!(step.uniforms[4], level);
            assert_eq!(step.uniforms[5], pass as u32);
            for slot in [0, 1, 2, 3, 6, 7] {
                assert_eq!(step.uniforms[slot], parameters[slot]);
            }
            assert_eq!(step.area, Some((160 >> level, 128 >> level)));
            assert_eq!(
                step.input_texture(),
                usize::from(pass == 1),
                "step {index} input"
            );
            assert_eq!(step.target_texture(), Some(1 - pass), "step {index} target");
        }
        let final_step = steps[10];
        assert_eq!((final_step.level, final_step.pass), (0, 2));
        assert_eq!(final_step.uniforms[4], 0);
        assert_eq!(final_step.uniforms[5], 2);
        assert_eq!(final_step.area, None);
        assert_eq!(final_step.input_texture(), 0);
        assert_eq!(final_step.target_texture(), None);
        for slot in [0, 1, 2, 3, 6, 7] {
            assert_eq!(final_step.uniforms[slot], parameters[slot]);
        }
    }

    #[test]
    fn the_planes_module_was_built_from_the_shader_as_it_is() {
        let stamp = include_str!("../pyrowave-planes.spv.sha256");
        let recorded = |name: &str| {
            stamp
                .lines()
                .filter(|line| !line.starts_with('#'))
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
                .map(str::trim)
                .unwrap_or_else(|| panic!("the stamp names no {name}"))
        };
        for (name, shader) in [
            ("pyrowave.hlsl", include_str!("../pyrowave.hlsl")),
            ("frame_warp.hlsl", include_str!("../frame_warp.hlsl")),
        ] {
            // LF line endings, whatever the checkout did to them.
            assert_eq!(
                sha256(shader.replace("\r\n", "\n").as_bytes()),
                recorded(name),
                "{name} changed: regenerate pyrowave-planes.spv with the glslangValidator command in docs/pyrowave-decode.md and update pyrowave-planes.spv.sha256"
            );
        }
        assert_eq!(
            sha256(include_bytes!("../pyrowave-planes.spv")),
            recorded("pyrowave-planes.spv"),
            "pyrowave-planes.spv changed without its stamp: put its SHA-256 in pyrowave-planes.spv.sha256"
        );
    }

    #[test]
    #[ignore = "manual 1080p GPU latency measurement"]
    fn gpu_wavelet_1080p_latency() {
        if crate::sdl::skip_without_display() {
            return;
        }
        unsafe {
            assert!(SDL_Init(SDL_INIT_VIDEO));
            #[cfg(windows)]
            {
                SDL_SetHint(SDL_HINT_RENDER_DRIVER, c"direct3d11".as_ptr());
                SDL_SetHint(SDL_HINT_RENDER_DIRECT3D_THREADSAFE, c"1".as_ptr());
            }
            let window =
                SDL_CreateWindow(c"Wavelet latency".as_ptr(), 1920, 1080, SDL_WINDOW_HIDDEN);
            let renderer = crate::sdl::create_renderer(window, true);
            assert!(!renderer.is_null());
            let target = SDL_CreateTexture(
                renderer,
                SDL_PIXELFORMAT_RGBA64_FLOAT,
                SDL_TEXTUREACCESS_TARGET,
                1920,
                1080,
            );
            for full in [false, true] {
                let mut decoder = super::super::pyrowave::Decoder::new(1920, 1080, full).unwrap();
                let mut bytes = vec![1, 0, 0, 0, 8, 0, 0, 0];
                bytes.extend_from_slice(&(0x8000_0000u32 | 1919 | (1079 << 14)).to_le_bytes());
                bytes.extend_from_slice(&(u32::from(full) << 26).to_le_bytes());
                let gpu = Reconstruction::new(
                    renderer,
                    target,
                    [
                        1920,
                        1080,
                        1920,
                        1088,
                        0,
                        0,
                        5 | (u32::from(full) << 5),
                        1.0f32.to_bits(),
                    ],
                )
                .unwrap();
                let start = std::time::Instant::now();
                let mut stages = [0.0f64; 3];
                for _ in 0..30 {
                    let step = std::time::Instant::now();
                    decoder.coefficients(&bytes).unwrap();
                    let frame = decoder.coefficient_frame().unwrap();
                    stages[0] += step.elapsed().as_secs_f64();
                    let step = std::time::Instant::now();
                    assert!(gpu.draw(renderer, target, &frame));
                    stages[1] += step.elapsed().as_secs_f64();
                    let step = std::time::Instant::now();
                    assert!(SDL_SetRenderTarget(renderer, target));
                    let pixels = SDL_RenderReadPixels(
                        renderer,
                        &SDL_Rect {
                            x: 0,
                            y: 0,
                            w: 1,
                            h: 1,
                        },
                    );
                    assert!(!pixels.is_null());
                    SDL_DestroySurface(pixels);
                    SDL_SetRenderTarget(renderer, ptr::null_mut());
                    stages[2] += step.elapsed().as_secs_f64();
                }
                eprintln!(
                    "1080p 444={full}: {:.2} ms/frame (empty entropy, allocation + upload + wavelets + synchronous one-pixel readback)",
                    start.elapsed().as_secs_f64() * 1000.0 / 30.0
                );
                eprintln!(
                    "CPU coefficients / submit / sync readback ms: {:?}",
                    stages.map(|seconds| seconds * 1000.0 / 30.0)
                );
            }
            SDL_DestroyTexture(target);
            SDL_DestroyRenderer(renderer);
            SDL_DestroyWindow(window);
            SDL_Quit();
        }
    }

    /// Reads a render target back as tightly packed RGBA32F bytes.
    unsafe fn read_back(renderer: *mut SDL_Renderer, texture: *mut SDL_Texture) -> Vec<u8> {
        // SAFETY: caller guarantees `renderer` and `texture` are live on this thread.
        unsafe {
            assert!(SDL_SetRenderTarget(renderer, texture));
            let readback = SDL_RenderReadPixels(renderer, ptr::null());
            assert!(!readback.is_null(), "{}", crate::sdl::error());
            let pixels = SDL_ConvertSurface(readback, SDL_PIXELFORMAT_RGBA128_FLOAT);
            SDL_DestroySurface(readback);
            assert!(!pixels.is_null());
            let row = (*pixels).w as usize * 16;
            let mut bytes = Vec::new();
            for y in 0..(*pixels).h as usize {
                bytes.extend_from_slice(std::slice::from_raw_parts(
                    ((*pixels).pixels as *const u8).add(y * (*pixels).pitch as usize),
                    row,
                ));
            }
            SDL_DestroySurface(pixels);
            SDL_SetRenderTarget(renderer, ptr::null_mut());
            bytes
        }
    }

    #[test]
    #[ignore = "requires a D3D11 or Vulkan display"]
    fn single_upload_draws_the_same_pixels_as_uploading_both_textures() {
        if crate::sdl::skip_without_display() {
            return;
        }
        unsafe {
            assert!(SDL_Init(SDL_INIT_VIDEO), "{}", crate::sdl::error());
            #[cfg(windows)]
            {
                SDL_SetHint(SDL_HINT_RENDER_DRIVER, c"direct3d11".as_ptr());
                SDL_SetHint(SDL_HINT_RENDER_DIRECT3D_THREADSAFE, c"1".as_ptr());
            }
            let window = SDL_CreateWindow(c"Wavelet upload".as_ptr(), 132, 98, SDL_WINDOW_HIDDEN);
            let renderer = crate::sdl::create_renderer(window, true);
            assert!(!renderer.is_null(), "{}", crate::sdl::error());
            let cases: [(&[u8], bool, bool); 4] = [
                (
                    include_bytes!("../../tests/fixtures/pyrowave-420-8.bin"),
                    false,
                    false,
                ),
                (
                    include_bytes!("../../tests/fixtures/pyrowave-444-8.bin"),
                    true,
                    false,
                ),
                (
                    include_bytes!("../../tests/fixtures/pyrowave-420-10.bin"),
                    false,
                    true,
                ),
                (
                    include_bytes!("../../tests/fixtures/pyrowave-444-10.bin"),
                    true,
                    true,
                ),
            ];
            for (data, full, ten) in cases {
                let (width, height) = if full { (131, 97) } else { (132, 98) };
                let mut decoder =
                    super::super::pyrowave::Decoder::new(width, height, full).unwrap();
                decoder.coefficients(data).unwrap();
                let frame = decoder.coefficient_frame().unwrap();
                let target = SDL_CreateTexture(
                    renderer,
                    SDL_PIXELFORMAT_RGBA64_FLOAT,
                    SDL_TEXTUREACCESS_TARGET,
                    width as i32,
                    height as i32,
                );
                let mut gpu = Reconstruction::new(
                    renderer,
                    target,
                    [
                        width as u32,
                        height as u32,
                        160,
                        128,
                        0,
                        0,
                        5 | (u32::from(ten) << 4) | (u32::from(full) << 5),
                        1.0f32.to_bits(),
                    ],
                )
                .unwrap();
                // Draw twice per mode so a stale second texture from the previous frame would show;
                // the single-upload draws start from a second texture full of NaNs.
                let mut pictures = Vec::new();
                for both in [true, false, true, false] {
                    gpu.upload_both = both;
                    if !both {
                        // Poison the second texture: a pass that read outside the area the
                        // vertical pass wrote would carry the NaNs into the picture.
                        let nan = vec![
                            0x7E00u16;
                            gpu.parameters[2] as usize * gpu.parameters[3] as usize * 4
                        ];
                        assert!(
                            SDL_UpdateTexture(
                                gpu.textures[1],
                                ptr::null(),
                                nan.as_ptr().cast(),
                                gpu.parameters[2] as i32 * 8
                            ),
                            "{}",
                            crate::sdl::error()
                        );
                    }
                    assert!(
                        gpu.draw(renderer, target, &frame),
                        "{}",
                        crate::sdl::error()
                    );
                    pictures.push((
                        read_back(renderer, target),
                        read_back(renderer, gpu.textures[0]),
                    ));
                }
                assert!(
                    pictures[0].0 == pictures[1].0 && pictures[0].0 == pictures[3].0,
                    "444={full} ten={ten}: target differs with a single upload"
                );
                assert!(
                    pictures[0].1 == pictures[1].1 && pictures[0].1 == pictures[3].1,
                    "444={full} ten={ten}: first texture differs with a single upload"
                );
                drop(gpu);
                SDL_DestroyTexture(target);
            }
            SDL_DestroyRenderer(renderer);
            SDL_DestroyWindow(window);
            SDL_Quit();
        }
    }

    #[test]
    #[ignore = "requires a D3D11 or Vulkan display"]
    fn gpu_wavelets_match_reference_planes() {
        if crate::sdl::skip_without_display() {
            return;
        }
        unsafe {
            assert!(SDL_Init(SDL_INIT_VIDEO), "{}", crate::sdl::error());
            #[cfg(windows)]
            {
                SDL_SetHint(SDL_HINT_RENDER_DRIVER, c"direct3d11".as_ptr());
                SDL_SetHint(SDL_HINT_RENDER_DIRECT3D_THREADSAFE, c"1".as_ptr());
            }
            let window =
                SDL_CreateWindow(c"Wavelet conformance".as_ptr(), 132, 98, SDL_WINDOW_HIDDEN);
            let renderer = crate::sdl::create_renderer(window, true);
            assert!(!renderer.is_null(), "{}", crate::sdl::error());
            let cases: [(&[u8], bool, bool); 4] = [
                (
                    include_bytes!("../../tests/fixtures/pyrowave-420-8.bin"),
                    false,
                    false,
                ),
                (
                    include_bytes!("../../tests/fixtures/pyrowave-444-8.bin"),
                    true,
                    false,
                ),
                (
                    include_bytes!("../../tests/fixtures/pyrowave-420-10.bin"),
                    false,
                    true,
                ),
                (
                    include_bytes!("../../tests/fixtures/pyrowave-444-10.bin"),
                    true,
                    true,
                ),
            ];
            for (data, full, ten) in cases {
                let (width, height) = if full { (131, 97) } else { (132, 98) };
                let mut decoder =
                    super::super::pyrowave::Decoder::new(width, height, full).unwrap();
                decoder.coefficients(data).unwrap();
                let frame = decoder.coefficient_frame().unwrap();
                decoder.decode(data).unwrap();
                let target = SDL_CreateTexture(
                    renderer,
                    SDL_PIXELFORMAT_RGBA64_FLOAT,
                    SDL_TEXTUREACCESS_TARGET,
                    width as i32,
                    height as i32,
                );
                let gpu = Reconstruction::new(
                    renderer,
                    target,
                    [
                        width as u32,
                        height as u32,
                        160,
                        128,
                        0,
                        0,
                        5 | (u32::from(ten) << 4) | (u32::from(full) << 5),
                        1.0f32.to_bits(),
                    ],
                )
                .unwrap_or_else(|| panic!("wavelet shaders: {}", crate::sdl::error()));
                assert!(
                    gpu.draw(renderer, target, &frame),
                    "{}",
                    crate::sdl::error()
                );
                assert!(SDL_GetRenderTarget(renderer).is_null());
                assert!(SDL_SetRenderTarget(renderer, gpu.textures[0]));
                let readback = SDL_RenderReadPixels(renderer, ptr::null());
                assert!(!readback.is_null(), "{}", crate::sdl::error());
                let pixels = SDL_ConvertSurface(readback, SDL_PIXELFORMAT_RGBA128_FLOAT);
                SDL_DestroySurface(readback);
                assert!(!pixels.is_null());
                let mut maximum_error = 0.0f32;
                let mut squared_error = 0.0f64;
                let mut samples = 0;
                for plane in 0..3 {
                    let shift = usize::from(plane != 0 && !full);
                    for y in 0..height >> shift {
                        let row = std::slice::from_raw_parts(
                            ((*pixels).pixels as *const u8)
                                .add(y * (*pixels).pitch as usize)
                                .cast::<f32>(),
                            160 * 4,
                        );
                        for x in 0..width >> shift {
                            let expected = decoder.sample(plane, x << shift, y << shift);
                            let actual = (row[x * 4 + plane] + 0.5).clamp(0.0, 1.0);
                            maximum_error = maximum_error.max((actual - expected).abs());
                            squared_error += f64::from(actual - expected).powi(2);
                            samples += 1;
                        }
                    }
                }
                let rms = (squared_error / f64::from(samples)).sqrt();
                eprintln!("444={full}, ten={ten}: max={maximum_error}, rms={rms}");
                assert!(
                    maximum_error < 1.0 / 255.0 && rms < 0.001,
                    "GPU wavelet error exceeds one 8-bit code value"
                );
                SDL_DestroySurface(pixels);
                SDL_SetRenderTarget(renderer, ptr::null_mut());
                drop(gpu);
                SDL_DestroyTexture(target);
            }
            SDL_DestroyRenderer(renderer);
            SDL_DestroyWindow(window);
            SDL_Quit();
        }
    }
}
