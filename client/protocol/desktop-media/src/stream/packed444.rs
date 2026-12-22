//! Hardware-decoded packed 4:4:4 chroma probe fixtures and readback verification.

use crate::media;
use sdl3_sys::everything::*;
use std::ptr;

/// Coded dimensions of each desktop packed 4:4:4 probe fixture: 256x256 coded 4:2:0 (256x128
/// logical packed 4:4:4), above every hardware backend's minimum picture size (NVDEC's HEVC
/// minimum is 144x144, which the legacy 128x128 fixtures were under, #325).
const FIXTURE_WIDTH: u32 = 256;
const FIXTURE_HEIGHT: u32 = 256;
const LOGICAL_WIDTH: u32 = FIXTURE_WIDTH;
const LOGICAL_HEIGHT: u32 = FIXTURE_HEIGHT / 2;

/// The fixtures: standard lossy 256x256 HEVC (Level 2.1, `transquant_bypass_enabled_flag=0`) and
/// AV1 (Main profile, non-lossless) 8- and 10-bit (`mode % 2`) flat-block pictures whose decoded
/// planes match [`fixture_y_sample`] and [`fixture_uv_sample`] bit-for-bit, each decoded once and
/// drawn with both packings.
const FIXTURES: [(media::Codec, &[u8]); 4] = [
    (media::Codec::Hevc, include_bytes!("packed444/hevc-8.bin")),
    (media::Codec::Hevc, include_bytes!("packed444/hevc-10.bin")),
    (media::Codec::Av1, include_bytes!("packed444/av1-8.bin")),
    (media::Codec::Av1, include_bytes!("packed444/av1-10.bin")),
];

/// One fixture's decoded picture, or why it did not decode, with its mode: the bit in the packed
/// check's answer, and `mode % 2` its depth.
pub type Decoded = (usize, Result<media::Frame, String>);

/// Every fixture's result (`decode_all`).
pub type Decodes = Vec<Decoded>;

/// The packed check, decoded and drawn on the calling thread. A launch splits it instead
/// ([`decode_all`] on a worker, [`draw_decoded`] on the renderer's thread), so a driver reset in a
/// decoder call does not hold the frame that draws the window and carries Cancel.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // macOS checks it at start; tests elsewhere.
pub fn probe(renderer: *mut SDL_Renderer, hardware: media::Hardware) -> Result<u8, String> {
    draw_decoded(renderer, decode_all(hardware)?)
}

/// The packed check's fixtures decoded with `hardware`, each with its mode (the bit in the answer;
/// `mode % 2` is its depth), and why it did not decode. The renderer's SDL GPU device is not
/// needed: VAAPI pictures map into the GPU device `Hardware::Auto` names, as on the stream.
pub fn decode_all(hardware: media::Hardware) -> Result<Decodes, String> {
    if hardware == media::Hardware::None {
        return Err("Packed full chroma requires hardware decoding".into());
    }
    Ok(FIXTURES
        .iter()
        .enumerate()
        .map(|(mode, &(codec, data))| (mode, decode(hardware, codec, data, mode % 2 != 0)))
        .collect())
}

/// Draws [`decode_all`]'s pictures and reads them back on `renderer`'s thread, which owns its
/// targets: the modes whose pictures came out right, or why none did.
pub fn draw_decoded(renderer: *mut SDL_Renderer, decoded: Decodes) -> Result<u8, String> {
    let mut modes = 0;
    let mut failures = Vec::new();
    for (mode, outcome) in decoded {
        let label = fixture_label(mode);
        let result = outcome.and_then(|frame| {
            [1, 2]
                .into_iter()
                .try_for_each(|packing| draw(renderer, &frame, mode % 2 != 0, packing))
        });
        match result {
            Ok(()) => modes |= 1 << mode,
            Err(reason) => {
                let failure = format!("{label}: {reason}");
                eprintln!("packed full chroma: {failure}");
                failures.push(failure);
            }
        }
    }
    if modes == 0 {
        Err(failures.join("; "))
    } else {
        Ok(modes)
    }
}

fn fixture_label(mode: usize) -> String {
    format!(
        "{:?} {}-bit",
        FIXTURES[mode].0,
        if mode.is_multiple_of(2) { 8 } else { 10 }
    )
}

/// Tries each backend in `order` in turn so a backend that opens but fails to decode the fixture
/// (or silently falls back to software) lets the next backend in the stream's order try.
fn first_that_decodes<T>(
    mut order: Vec<media::Hardware>,
    mut attempt: impl FnMut(
        Vec<media::Hardware>,
    ) -> Result<(media::Hardware, Result<T, String>), String>,
) -> Result<T, String> {
    let mut failures = Vec::new();
    loop {
        match attempt(order.clone()) {
            Ok((_, Ok(decoded))) => return Ok(decoded),
            Ok((backend, Err(reason))) => {
                failures.push(format!("{}: {reason}", backend.label()));
                order = super::pipeline::backends_after(order, backend);
                if order.is_empty() {
                    break;
                }
            }
            Err(reason) => {
                failures.push(reason);
                break;
            }
        }
    }
    Err(failures.join("; "))
}

/// Decodes one packed 4:4:4 sampling fixture with `decoder`, enforcing hardware execution and
/// expected geometry/depth.
fn decode_fixture_frame(
    decoder: &mut media::VideoDecoder,
    data: &[u8],
    ten_bit: bool,
) -> Result<media::Frame, String> {
    let received = if decoder.asynchronous() {
        let first = decoder.send(data, 0);
        if first < 0 {
            return Err(format!(
                "decoder rejected the sampling fixture ({first}: {})",
                media::error(first)
            ));
        }
        let mut early = None;
        for pts in 1..3i64 {
            match decoder.receive() {
                media::Received::Frame(frame) => {
                    early = Some(media::Received::Frame(frame));
                    break;
                }
                media::Received::Error => {
                    early = Some(media::Received::Error);
                    break;
                }
                media::Received::None => {}
            }
            if decoder.send(data, pts) < 0 {
                break;
            }
        }
        if let Some(received) = early {
            received
        } else {
            let drain_status = decoder.drain();
            if drain_status < 0 {
                return Err(format!(
                    "decoder refused end of fixture input ({drain_status}: {})",
                    media::error(drain_status)
                ));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
            let mut received = decoder.receive();
            while matches!(received, media::Received::None) && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
                received = decoder.receive();
            }
            received
        }
    } else {
        let status = decoder.send(data, 0);
        if status < 0 {
            return Err(format!(
                "decoder rejected the sampling fixture ({status}: {})",
                media::error(status)
            ));
        }
        decoder.receive()
    };
    let frame = match received {
        media::Received::Frame(_) if decoder.refused() => {
            return Err("the picture came out in memory, not the hardware decoder's".into());
        }
        media::Received::Frame(frame) => frame,
        media::Received::None => return Err("decoder produced no fixture frame".into()),
        media::Received::Error => return Err("fixture decoding failed".into()),
    };
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
    let frame = if frame.info().kind == media::FRAME_VIDEOTOOLBOX {
        frame
            .map_to_memory()
            .ok_or("VideoToolbox could not map the packed picture")?
    } else {
        frame
    };
    let info = frame.info();
    if info.width != FIXTURE_WIDTH as i32
        || info.height != FIXTURE_HEIGHT as i32
        || (info.ten_bit != 0) != ten_bit
    {
        return Err(format!(
            "decoded fixture has unexpected geometry or depth: {}x{}, ten bit={}",
            info.width, info.height, info.ten_bit
        ));
    }
    Ok(frame)
}

/// The fixture `data` decoded with `hardware` as a packed 4:2:0 picture of the mode's depth.
fn decode(
    hardware: media::Hardware,
    codec: media::Codec,
    data: &[u8],
    ten_bit: bool,
) -> Result<media::Frame, String> {
    let pictures = media::Pictures {
        ten_bit,
        chroma444: false,
        packed: true,
        waiting: 0,
        vaapi_node: media::vaapi_node(hardware),
        width: FIXTURE_WIDTH,
        height: FIXTURE_HEIGHT,
        probe_only: true,
    };
    first_that_decodes(hardware.order(), |order| {
        let mut decoder = media::VideoDecoder::open_any(codec, pictures, order, true, |_, _| {})?;
        #[cfg(target_os = "linux")]
        if let media::Hardware::Auto(gpu, _) = hardware
            && !gpu.is_null()
        {
            decoder.map_to_vulkan(gpu);
        }
        let decoded = decode_fixture_frame(&mut decoder, data, ten_bit);
        Ok((decoder.hardware, decoded))
    })
}

/// Draws `frame` into `target` as packing `packing` and reads it back, comparing every sample:
/// what the stream's presenter does with this renderer.
fn draw(
    renderer: *mut SDL_Renderer,
    frame: &media::Frame,
    ten_bit: bool,
    packing: u32,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let info = frame.info();
    // SAFETY: The temporary target and readback surfaces belong to this renderer thread.
    unsafe {
        let target = SDL_CreateTexture(
            renderer,
            SDL_PIXELFORMAT_RGBA64_FLOAT,
            SDL_TEXTUREACCESS_TARGET,
            LOGICAL_WIDTH as i32,
            LOGICAL_HEIGHT as i32,
        );
        if target.is_null() {
            return Err(format!(
                "float reconstruction target: {}",
                crate::sdl::error()
            ));
        }
        let parameters = [
            LOGICAL_WIDTH,
            LOGICAL_HEIGHT,
            LOGICAL_WIDTH,
            LOGICAL_HEIGHT,
            u32::from(ten_bit),
            1,
            1,
            u32::from(ten_bit),
            2.0f32.to_bits(),
            packing,
            0,
            0,
        ];
        #[cfg(target_os = "linux")]
        let mapped = media::PlanarLayout::of_vulkan(&info)
            .map(|layout| draw_mapped(renderer, target, frame, layout, &parameters));
        #[cfg(not(target_os = "linux"))]
        let mapped: Option<Result<(Reconstruction, ()), String>> = None;
        let mut failed = None;
        let (reconstruction, mut valid, _planes) = match mapped {
            Some(Ok((reconstruction, planes))) => (Some(reconstruction), true, Some(planes)),
            Some(Err(error)) => {
                failed = Some(error);
                (None, false, None)
            }
            None => {
                let mut reconstruction = Reconstruction::new(renderer, target, &parameters);
                let valid = reconstruction
                    .as_mut()
                    .is_some_and(|r| r.draw(renderer, target, frame, &parameters));
                (reconstruction, valid, None)
            }
        };
        let mut reason = failed
            .unwrap_or_else(|| format!("GPU reconstruction unavailable: {}", crate::sdl::error()));
        let previous = SDL_GetRenderTarget(renderer);
        if valid && SDL_SetRenderTarget(renderer, target) {
            let surface = SDL_RenderReadPixels(renderer, ptr::null());
            valid = !surface.is_null();
            if valid {
                let pixels = SDL_ConvertSurface(surface, SDL_PIXELFORMAT_RGBA128_FLOAT);
                SDL_DestroySurface(surface);
                valid = !pixels.is_null();
                if valid {
                    let pixels_ref = &*pixels;
                    for y in 0..LOGICAL_HEIGHT as usize {
                        let row = std::slice::from_raw_parts(
                            (pixels_ref.pixels as *const u8)
                                .add(y * pixels_ref.pitch as usize)
                                .cast::<f32>(),
                            LOGICAL_WIDTH as usize * 4,
                        );
                        for x in 0..LOGICAL_WIDTH as usize {
                            let expected = fixture_rgb(x, y, ten_bit, packing)
                                .map(|v| if ten_bit { v / 2.0 } else { v });
                            let matches =
                                expected.iter().zip(&row[x * 4..x * 4 + 3]).all(|(&a, &b)| {
                                    b.is_finite() && (a - b).abs() < 0.002 + a.abs() * 0.004
                                });
                            if valid && !matches {
                                reason = format!(
                                    "reconstruction differs at ({x}, {y}): expected {expected:?}, got {:?}",
                                    &row[x * 4..x * 4 + 3]
                                );
                            }
                            valid &= matches;
                        }
                    }
                    SDL_DestroySurface(pixels);
                }
            }
        } else {
            valid = false;
        }
        SDL_SetRenderTarget(renderer, previous);
        drop(reconstruction);
        SDL_DestroyTexture(target);
        if valid { Ok(()) } else { Err(reason) }
    }
}

/// Draws a Vulkan picture (mapped VAAPI or Vulkan video) into `target` from its planes, as the
/// presenter does; the reconstruction and planes stay alive until the target is read.
#[cfg(target_os = "linux")]
unsafe fn draw_mapped(
    renderer: *mut SDL_Renderer,
    target: *mut SDL_Texture,
    frame: &media::Frame,
    layout: media::PlanarLayout,
    parameters: &[u32; 12],
) -> Result<(Reconstruction, crate::vulkan_video::Planes), String> {
    // SAFETY: The probe's live renderer on its thread, and a live Vulkan frame of a decoder on its
    // device (`media::vaapi_node`, `vulkan_video::device_context`); both outlive what is made here.
    unsafe {
        let device = crate::sdl::renderer_pointer(renderer, SDL_PROP_RENDERER_GPU_DEVICE_POINTER);
        let mut planes = crate::vulkan_video::Planes::new(
            device.cast(),
            layout.width,
            layout.height,
            layout.ten_bit,
            layout.chroma444,
        )
        .map_err(|error| format!("planes of the mapped picture: {error}"))?;
        let reconstruction = Reconstruction::for_planes(renderer, planes.textures())?;
        let raw = frame
            .raw_ptr()
            .ok_or("mapped picture has no FFmpeg frame")?;
        planes
            .copy(renderer, raw)
            .map_err(|error| format!("copying the mapped picture: {error}"))?;
        if !reconstruction.draw_planes(renderer, target, parameters) {
            return Err(format!(
                "GPU reconstruction from planes: {}",
                crate::sdl::error()
            ));
        }
        Ok((reconstruction, planes))
    }
}

/// Expected coded luma sample at `(px, py)` in the 256x256 flat-block packed 4:4:4 probe fixture
/// (8x8 grid of 32x32 blocks; top 4 block rows hold logical Y and bottom 4 hold odd-x U/V).
fn fixture_y_sample(px: usize, py: usize, ten_bit: bool) -> usize {
    let (bx, by) = (px / 32, py / 32);
    let idx = by * 8 + bx;
    if ten_bit {
        if by < 4 {
            160 + ((idx * 77 + by * 29 + 19) % 704)
        } else {
            384 + (((idx - 32) * 53 + by * 19 + 11) % 256)
        }
    } else if by < 4 {
        40 + ((idx * 19 + bx * 7 + 5) % 176)
    } else {
        96 + (((idx - 32) * 13 + bx * 5 + 3) % 64)
    }
}

/// Expected coded 4:2:0 `(U, V)` sample at `(cx, cy)` in the 128x128 chroma planes of the 256x256
/// packed 4:4:4 probe fixture (8x8 grid of 16x16 blocks).
fn fixture_uv_sample(cx: usize, cy: usize, ten_bit: bool) -> (usize, usize) {
    let (cbx, cby) = (cx / 16, cy / 16);
    let idx = cby * 8 + cbx;
    if ten_bit {
        (
            384 + ((idx * 53 + cby * 21 + 43) % 256),
            384 + ((idx * 69 + cby * 37 + 115) % 256),
        )
    } else {
        (
            96 + ((idx * 13 + cbx * 5 + 11) % 64),
            96 + ((idx * 17 + cby * 9 + 29) % 64),
        )
    }
}

fn fixture_rgb(x: usize, y: usize, ten_bit: bool, packing: u32) -> [f32; 3] {
    let maximum: i32 = if ten_bit { 1023 } else { 255 };
    let logical_w = LOGICAL_WIDTH as usize;
    let logical_h = LOGICAL_HEIGHT as usize;
    let luma = fixture_y_sample(x, y, ten_bit) as f32;
    let (u, v) = if packing == 2 {
        let (bu, bv) = fixture_uv_sample(x / 2, y / 2, ten_bit);
        let mut uv = [bu, bv];
        let detail = if !x.is_multiple_of(2) {
            Some([
                fixture_y_sample(x / 2, logical_h + y, ten_bit),
                fixture_y_sample(logical_w / 2 + x / 2, logical_h + y, ten_bit),
            ])
        } else if !y.is_multiple_of(2) {
            let (du, dv) = fixture_uv_sample(x / 2, logical_h / 2 + y / 2, ten_bit);
            Some([du, dv])
        } else {
            None
        };
        if let Some(detail) = detail {
            for plane in 0..2 {
                uv[plane] = (uv[plane] as i32 + 2 * detail[plane] as i32 - maximum - 1)
                    .clamp(0, maximum) as usize;
            }
        }
        (uv[0], uv[1])
    } else if x.is_multiple_of(2) {
        fixture_uv_sample(x / 2, y, ten_bit)
    } else {
        (
            fixture_y_sample(x / 2, logical_h + y, ten_bit),
            fixture_y_sample(logical_w / 2 + x / 2, logical_h + y, ten_bit),
        )
    };
    let center = if ten_bit { 512.0 } else { 128.0 };
    let y = luma / maximum as f32;
    let u = (u as f32 - center) / maximum as f32;
    let v = (v as f32 - center) / maximum as f32;
    let (kr, kb) = if ten_bit {
        (0.2627, 0.0593)
    } else {
        (0.2126, 0.0722)
    };
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    let rgb = [r, g, b].map(|v: f32| {
        let v = v.clamp(0.0, 1.0);
        if ten_bit {
            let p = v.powf(1.0 / 78.84375);
            ((p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p).max(0.000001))
                .powf(16384.0 / 2610.0)
                * 125.0
        } else if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    if ten_bit {
        [
            1.660491 * rgb[0] - 0.587641 * rgb[1] - 0.072850 * rgb[2],
            -0.124550 * rgb[0] + 1.1329 * rgb[1] - 0.008349 * rgb[2],
            -0.018151 * rgb[0] - 0.100579 * rgb[1] + 1.11873 * rgb[2],
        ]
    } else {
        rgb
    }
}

pub struct Reconstruction {
    #[cfg(windows)]
    native: Option<super::d3d11::Packed>,
    device: *mut SDL_GPUDevice,
    buffer: *mut SDL_GPUBuffer,
    transfer: *mut SDL_GPUTransferBuffer,
    state: *mut SDL_GPURenderState,
    shader: *mut SDL_GPUShader,
    /// The plane textures' sampler of a reconstruction from Vulkan planes (`for_planes`).
    sampler: *mut SDL_GPUSampler,
    bytes: u32,
}

impl Reconstruction {
    pub fn new(
        renderer: *mut SDL_Renderer,
        _target: *mut SDL_Texture,
        parameters: &[u32; 12],
    ) -> Option<Self> {
        let mut result = Self {
            #[cfg(windows)]
            native: None,
            device: ptr::null_mut(),
            buffer: ptr::null_mut(),
            transfer: ptr::null_mut(),
            state: ptr::null_mut(),
            shader: ptr::null_mut(),
            sampler: ptr::null_mut(),
            bytes: 0,
        };
        // SAFETY: Renderer and target are live and owned by the presenting thread.
        unsafe {
            #[cfg(windows)]
            {
                let device = crate::render_device::live_renderer_pointer(
                    renderer,
                    SDL_PROP_RENDERER_D3D11_DEVICE_POINTER,
                );
                if !device.is_null() {
                    let texture = if _target.is_null() {
                        ptr::null_mut()
                    } else {
                        SDL_GetPointerProperty(
                            SDL_GetTextureProperties(_target),
                            SDL_PROP_TEXTURE_D3D11_TEXTURE_POINTER,
                            ptr::null_mut(),
                        )
                    };
                    result.native = super::d3d11::Packed::new(
                        device,
                        texture,
                        parameters[2] as i32,
                        parameters[3] as i32 * 2,
                        parameters[4] != 0,
                        parameters[7] != 0,
                    )
                    .map_err(|e| eprintln!("nightjar: packed reconstruction: {e}"))
                    .ok();
                    return result.native.is_some().then_some(result);
                }
            }
            result.device = SDL_GetPointerProperty(
                SDL_GetRendererProperties(renderer),
                SDL_PROP_RENDERER_GPU_DEVICE_POINTER,
                ptr::null_mut(),
            )
            .cast();
            if result.device.is_null() {
                return None;
            }
            result.shader =
                SDL_CreateGPUShader(result.device, &super::shader::Shader::Packed.info());
            result.bytes =
                parameters[2] * parameters[3] * 3 * if parameters[4] != 0 { 2 } else { 1 };
            result.buffer = SDL_CreateGPUBuffer(
                result.device,
                &SDL_GPUBufferCreateInfo {
                    usage: SDL_GPU_BUFFERUSAGE_GRAPHICS_STORAGE_READ,
                    size: result.bytes,
                    ..Default::default()
                },
            );
            result.transfer = SDL_CreateGPUTransferBuffer(
                result.device,
                &SDL_GPUTransferBufferCreateInfo {
                    usage: SDL_GPU_TRANSFERBUFFERUSAGE_UPLOAD,
                    size: result.bytes,
                    ..Default::default()
                },
            );
            if result.shader.is_null() || result.buffer.is_null() || result.transfer.is_null() {
                return None;
            }
            result.state = SDL_CreateGPURenderState(
                renderer,
                &SDL_GPURenderStateCreateInfo {
                    fragment_shader: result.shader,
                    num_storage_buffers: 1,
                    storage_buffers: &result.buffer,
                    ..Default::default()
                },
            );
            (!result.state.is_null()).then_some(result)
        }
    }

    /// The reconstruction from the Y and UV plane textures of a picture mapped into Vulkan
    /// (`vulkan_video::Planes::textures`, sized to the coded picture), with `packed444-planes.spv`:
    /// no picture crosses memory (#80: each 3840x4320 copy left the decoder 80 ms behind).
    ///
    /// # Safety
    /// `renderer` is the presenting thread's live GPU renderer, and `textures` live on its device
    /// until this is dropped.
    #[cfg(target_os = "linux")]
    pub unsafe fn for_planes(
        renderer: *mut SDL_Renderer,
        textures: [*mut SDL_GPUTexture; 2],
    ) -> Result<Self, String> {
        let mut result = Self {
            device: ptr::null_mut(),
            buffer: ptr::null_mut(),
            transfer: ptr::null_mut(),
            state: ptr::null_mut(),
            shader: ptr::null_mut(),
            sampler: ptr::null_mut(),
            bytes: 0,
        };
        // SAFETY: As the caller promises; every object made here is released on drop.
        unsafe {
            result.device =
                crate::sdl::renderer_pointer(renderer, SDL_PROP_RENDERER_GPU_DEVICE_POINTER).cast();
            if result.device.is_null() {
                return Err("the renderer has no GPU device".into());
            }
            let code = include_bytes!("../packed444-planes.spv");
            result.shader = SDL_CreateGPUShader(
                result.device,
                &SDL_GPUShaderCreateInfo {
                    code: code.as_ptr(),
                    code_size: code.len(),
                    entrypoint: c"fragment".as_ptr(),
                    format: SDL_GPU_SHADERFORMAT_SPIRV,
                    stage: SDL_GPU_SHADERSTAGE_FRAGMENT,
                    num_samplers: 2,
                    num_uniform_buffers: 1,
                    ..Default::default()
                },
            );
            if result.shader.is_null() {
                return Err(format!(
                    "the packed plane shader cannot be created: {}",
                    crate::sdl::error()
                ));
            }
            // The shader loads texels by position; the sampler only completes the binding.
            result.sampler = SDL_CreateGPUSampler(
                result.device,
                &SDL_GPUSamplerCreateInfo {
                    min_filter: SDL_GPU_FILTER_NEAREST,
                    mag_filter: SDL_GPU_FILTER_NEAREST,
                    mipmap_mode: SDL_GPU_SAMPLERMIPMAPMODE_NEAREST,
                    address_mode_u: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    address_mode_v: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    address_mode_w: SDL_GPU_SAMPLERADDRESSMODE_CLAMP_TO_EDGE,
                    ..Default::default()
                },
            );
            if result.sampler.is_null() {
                return Err(format!(
                    "the packed plane sampler cannot be created: {}",
                    crate::sdl::error()
                ));
            }
            let bindings = textures.map(|texture| SDL_GPUTextureSamplerBinding {
                texture,
                sampler: result.sampler,
            });
            result.state = SDL_CreateGPURenderState(
                renderer,
                &SDL_GPURenderStateCreateInfo {
                    fragment_shader: result.shader,
                    num_sampler_bindings: 2,
                    sampler_bindings: bindings.as_ptr(),
                    ..Default::default()
                },
            );
            if result.state.is_null() {
                return Err(format!(
                    "the packed plane render state cannot be created: {}",
                    crate::sdl::error()
                ));
            }
        }
        Ok(result)
    }

    /// Draws the planes bound in `for_planes`, once the picture is copied into them, into `target`.
    #[cfg(target_os = "linux")]
    pub fn draw_planes(
        &self,
        renderer: *mut SDL_Renderer,
        target: *mut SDL_Texture,
        parameters: &[u32; 12],
    ) -> bool {
        // SAFETY: The live renderer of the presenting thread and objects made on it.
        unsafe { !self.sampler.is_null() && self.fill(renderer, target, parameters) }
    }

    /// Runs the shader over `target` with `parameters`.
    unsafe fn fill(
        &self,
        renderer: *mut SDL_Renderer,
        target: *mut SDL_Texture,
        parameters: &[u32; 12],
    ) -> bool {
        // SAFETY: As the callers promise: the renderer and target are live on this thread.
        unsafe {
            if !SDL_SetGPURenderStateFragmentUniforms(self.state, 0, parameters.as_ptr().cast(), 48)
            {
                return false;
            }
            let previous = SDL_GetRenderTarget(renderer);
            if !SDL_SetRenderTarget(renderer, target) {
                return false;
            }
            let ok = SDL_SetGPURenderState(renderer, self.state)
                && SDL_RenderFillRect(renderer, ptr::null())
                && SDL_FlushRenderer(renderer);
            SDL_SetGPURenderState(renderer, ptr::null_mut());
            SDL_SetRenderTarget(renderer, previous);
            ok
        }
    }

    #[cfg(windows)]
    pub fn upload(&mut self, frame: &media::Frame) -> bool {
        // SAFETY: The renderer owns native; FFmpeg keeps the decoder surface alive during the copy.
        frame.info().kind == media::FRAME_D3D11
            && self
                .native
                .as_ref()
                .is_some_and(|native| native.upload(frame))
    }

    #[cfg(all(windows, test))]
    pub fn present(
        &mut self,
        renderer: *mut SDL_Renderer,
        parameters: &[u32; 12],
        destination: &SDL_FRect,
    ) -> bool {
        self.present_warped(
            renderer,
            parameters,
            destination,
            &super::frame_warp::WarpDraw::default(),
        )
    }

    /// Draws the picture into `destination` of the back buffer, shifted by Frame Warp's `warp`.
    #[cfg(windows)]
    pub fn present_warped(
        &mut self,
        renderer: *mut SDL_Renderer,
        parameters: &[u32; 12],
        destination: &SDL_FRect,
        warp: &super::frame_warp::WarpDraw,
    ) -> bool {
        // SAFETY: All renderer calls and the native draw run on the presenting thread.
        unsafe {
            let swapchain = crate::render_device::live_renderer_pointer(
                renderer,
                SDL_PROP_RENDERER_D3D11_SWAPCHAIN_POINTER,
            );
            let properties = SDL_GetRendererProperties(renderer);
            let (mut width, mut height) = (0, 0);
            if swapchain.is_null()
                || !SDL_GetCurrentRenderOutputSize(renderer, &mut width, &mut height)
            {
                if let Some(native) = &self.native {
                    native.release_back_buffer();
                }
                return false;
            }
            // The kept view of the back buffer goes first if SDL is about to resize it at the flush.
            if let Some(native) = &self.native {
                native.keep_back_buffer_if(swapchain as usize, (width, height));
            }
            if !SDL_FlushRenderer(renderer) {
                if let Some(native) = &self.native {
                    native.release_back_buffer();
                }
                return false;
            }
            let output = SDL_GetNumberProperty(
                properties,
                SDL_PROP_RENDERER_OUTPUT_COLORSPACE_NUMBER,
                i64::from(SDL_COLORSPACE_SRGB.0),
            );
            let mut scale = 1.0;
            if !SDL_GetRenderColorScale(renderer, &mut scale) {
                return false;
            }
            scale *= SDL_GetFloatProperty(properties, SDL_PROP_RENDERER_SDR_WHITE_POINT_FLOAT, 1.0);
            let destination = [destination.x, destination.y, destination.w, destination.h];
            self.native.as_ref().is_some_and(|native| {
                native.present(
                    swapchain,
                    (width, height),
                    parameters,
                    &destination,
                    output == i64::from(SDL_COLORSPACE_SRGB_LINEAR.0),
                    scale,
                    warp,
                )
            })
        }
    }

    pub fn draw(
        &mut self,
        renderer: *mut SDL_Renderer,
        target: *mut SDL_Texture,
        frame: &media::Frame,
        parameters: &[u32; 12],
    ) -> bool {
        // SAFETY: The frame owns initialized raw planes. The validated coded dimensions
        // bound each row copy; SDL owns every mapped buffer and GPU object below.
        unsafe {
            #[cfg(windows)]
            if let Some(native) = &self.native {
                // SDL may resize its buffers at the flush: the presenting draw's view is let go first.
                native.release_back_buffer();
                if !SDL_FlushRenderer(renderer) {
                    return false;
                }
                return frame.info().kind == media::FRAME_D3D11 && native.draw(frame, parameters);
            }
            // Note: SDL 3.4's public GPU backend provides no API to import an IOSurface/CVPixelBuffer
            // directly into an SDL_GPUTexture/SDL_GPUBuffer, so upload uses GPU transfer staging.
            // Avoid a redundant pre-upload SDL_FlushRenderer here (fill() flushes after drawing)
            // and lock CVPixelBuffer planes directly before falling back to frame.map_to_memory().
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
            let (vt_lock, mapped_frame) = if frame.info().kind == media::FRAME_VIDEOTOOLBOX {
                let pb = match frame.raw_ptr() {
                    Some(raw) => (*raw).data[3].cast::<std::ffi::c_void>(),
                    None => ptr::null_mut(),
                };
                let locked = if pb.is_null() {
                    None
                } else {
                    super::macos_vt::native::lock_vt444_planes(pb)
                };
                if locked.is_some() {
                    (locked, None)
                } else {
                    let Some(mem) = frame.map_to_memory() else {
                        return false;
                    };
                    (None, Some(mem))
                }
            } else {
                (None, None)
            };
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
            let (info, plane_ptrs, plane_strides) = if let Some(ref locked) = vt_lock {
                (
                    frame.info(),
                    [locked.plane0.cast_const(), locked.plane1.cast_const()],
                    locked.row_bytes,
                )
            } else if let Some(ref mem) = mapped_frame {
                let m = mem.info();
                if !matches!(m.kind, media::FRAME_NV12 | media::FRAME_P010) {
                    return false;
                }
                (
                    m,
                    [
                        m.data[0].cast::<u8>().cast_const(),
                        m.data[1].cast::<u8>().cast_const(),
                    ],
                    [m.linesize[0], m.linesize[1]],
                )
            } else {
                let f_info = frame.info();
                if !matches!(f_info.kind, media::FRAME_NV12 | media::FRAME_P010) {
                    return false;
                }
                (
                    f_info,
                    [
                        f_info.data[0].cast::<u8>().cast_const(),
                        f_info.data[1].cast::<u8>().cast_const(),
                    ],
                    [f_info.linesize[0], f_info.linesize[1]],
                )
            };
            #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "tvos")))]
            let (info, plane_ptrs, plane_strides) = {
                let f_info = frame.info();
                if !matches!(f_info.kind, media::FRAME_NV12 | media::FRAME_P010) {
                    return false;
                }
                (
                    f_info,
                    [
                        f_info.data[0].cast::<u8>().cast_const(),
                        f_info.data[1].cast::<u8>().cast_const(),
                    ],
                    [f_info.linesize[0], f_info.linesize[1]],
                )
            };
            let row = info.width as usize * if info.ten_bit != 0 { 2 } else { 1 };
            if plane_strides[0] < row as i32 || plane_strides[1] < row as i32 {
                return false;
            }
            let mapped = SDL_MapGPUTransferBuffer(self.device, self.transfer, true).cast::<u8>();
            if mapped.is_null() {
                return false;
            }
            let mut offset = 0;
            for plane in 0..2 {
                let rows = info.height as usize / if plane == 0 { 1 } else { 2 };
                let stride = plane_strides[plane] as usize;
                if stride == row {
                    let bytes = row * rows;
                    ptr::copy_nonoverlapping(plane_ptrs[plane], mapped.add(offset), bytes);
                    offset += bytes;
                } else {
                    for y in 0..rows {
                        ptr::copy_nonoverlapping(
                            plane_ptrs[plane].add(y * stride),
                            mapped.add(offset),
                            row,
                        );
                        offset += row;
                    }
                }
            }
            SDL_UnmapGPUTransferBuffer(self.device, self.transfer);
            let commands = SDL_AcquireGPUCommandBuffer(self.device);
            if commands.is_null() {
                return false;
            }
            let copy = SDL_BeginGPUCopyPass(commands);
            SDL_UploadToGPUBuffer(
                copy,
                &SDL_GPUTransferBufferLocation {
                    transfer_buffer: self.transfer,
                    offset: 0,
                },
                &SDL_GPUBufferRegion {
                    buffer: self.buffer,
                    offset: 0,
                    size: self.bytes,
                },
                true,
            );
            SDL_EndGPUCopyPass(copy);
            if !SDL_SubmitGPUCommandBuffer(commands) {
                return false;
            }
            self.fill(renderer, target, parameters)
        }
    }
}

impl Drop for Reconstruction {
    fn drop(&mut self) {
        // SAFETY: These resources are owned here; the renderer/device outlives this object.
        unsafe {
            if !self.state.is_null() {
                SDL_DestroyGPURenderState(self.state);
            }
            if !self.buffer.is_null() {
                SDL_ReleaseGPUBuffer(self.device, self.buffer);
            }
            if !self.transfer.is_null() {
                SDL_ReleaseGPUTransferBuffer(self.device, self.transfer);
            }
            if !self.shader.is_null() {
                SDL_ReleaseGPUShader(self.device, self.shader);
            }
            if !self.sampler.is_null() {
                SDL_ReleaseGPUSampler(self.device, self.sampler);
            }
        }
    }
}

#[cfg(test)]
mod tests;
