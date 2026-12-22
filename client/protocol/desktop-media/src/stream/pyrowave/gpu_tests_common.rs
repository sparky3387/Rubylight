//! Shared fixtures, presenter readback, and picture comparison helpers for PyroWave GPU tests.

use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard};

use nightjar_core::sdp::{
    VIDEO_FORMAT_PYROWAVE, VIDEO_FORMAT_PYROWAVE_444, VIDEO_FORMAT_PYROWAVE_MAIN10,
    VIDEO_FORMAT_PYROWAVE_MAIN10_444,
};
use nightjar_core::session::VideoSetup;
use sdl3_sys::everything::*;

use super::super::{Output, Picture, Pyrowave};
use crate::stream::pipeline::Decoded;
use crate::stream::present::VideoTexture;
use crate::stream::pyrowave_sdk::{Api, DLL_NAME};

static GPU: Mutex<()> = Mutex::new(());

pub(in crate::stream::pyrowave) fn gpu_lock() -> MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(|e| e.into_inner())
}

pub(in crate::stream::pyrowave) fn load_sdk(default_dir: PathBuf, build_hint: &str) -> Arc<Api> {
    let dir = std::env::var_os("NIGHTJAR_PYROWAVE_SDK")
        .map(PathBuf::from)
        .unwrap_or(default_dir);
    Api::load_from(&dir.join(DLL_NAME))
        .unwrap_or_else(|e| panic!("{e}\nbuild it with {build_hint}"))
}

pub(in crate::stream::pyrowave) struct Case {
    pub(in crate::stream::pyrowave) bin: &'static [u8],
    pub(in crate::stream::pyrowave) width: usize,
    pub(in crate::stream::pyrowave) height: usize,
    pub(in crate::stream::pyrowave) full: bool,
    pub(in crate::stream::pyrowave) ten: bool,
}

pub(in crate::stream::pyrowave) fn cases() -> [Case; 4] {
    let c = |bin, width, height, full, ten| Case {
        bin,
        width,
        height,
        full,
        ten,
    };
    [
        c(
            &include_bytes!("../../../tests/fixtures/pyrowave-420-8.bin")[..],
            132,
            98,
            false,
            false,
        ),
        c(
            &include_bytes!("../../../tests/fixtures/pyrowave-420-10.bin")[..],
            132,
            98,
            false,
            true,
        ),
        c(
            &include_bytes!("../../../tests/fixtures/pyrowave-444-8.bin")[..],
            131,
            97,
            true,
            false,
        ),
        c(
            &include_bytes!("../../../tests/fixtures/pyrowave-444-10.bin")[..],
            131,
            97,
            true,
            true,
        ),
    ]
}

pub(in crate::stream::pyrowave) fn setup(
    width: usize,
    height: usize,
    full: bool,
    ten: bool,
    range: i32,
) -> VideoSetup {
    let format = match (full, ten) {
        (false, false) => VIDEO_FORMAT_PYROWAVE,
        (true, false) => VIDEO_FORMAT_PYROWAVE_444,
        (false, true) => VIDEO_FORMAT_PYROWAVE_MAIN10,
        (true, true) => VIDEO_FORMAT_PYROWAVE_MAIN10_444,
    };
    VideoSetup {
        format,
        width: width as i32,
        height: height as i32,
        fps: 60,
        chroma_packing: 0,
        logical_width: width as i32,
        logical_height: height as i32,
        color_space: 1,
        color_range: range,
    }
}

pub(in crate::stream::pyrowave) fn decoded(output: Output, setup: VideoSetup) -> Decoded {
    Decoded {
        picture: output.picture,
        setup,
        rtp: 0,
        number: 0,
        receive_us: 0,
        enqueue_us: 0,
        input_us: 0,
        ready_us: 0,
        host_latency: 0,
        capture_start_host_us: 0,
        early: 0,
        first_block_us: 0,
        visible: None,
    }
}

/// Uploads `decoded` the way the presenter does and reads the texture back as RGBA32F.
pub(in crate::stream::pyrowave) fn upload_and_readback(
    renderer: *mut SDL_Renderer,
    texture: &mut VideoTexture,
    decoded: &Decoded,
    ensure_sdl_texture: bool,
) -> Vec<f32> {
    assert!(
        texture.upload(renderer, decoded),
        "upload failed: {:?} {}",
        texture.failure,
        crate::sdl::error()
    );
    if ensure_sdl_texture {
        // Planes left for the back buffer (`draw_direct`) are drawn into the texture, as for SDL.
        let drawn = texture.sdl_texture(renderer);
        assert_eq!(drawn, texture.texture, "{:?}", texture.failure);
    }
    // SAFETY: The texture belongs to the live renderer; the surfaces are destroyed here.
    unsafe {
        assert!(
            SDL_SetRenderTarget(renderer, texture.texture),
            "{}",
            crate::sdl::error()
        );
        let readback = SDL_RenderReadPixels(renderer, ptr::null());
        assert!(!readback.is_null(), "{}", crate::sdl::error());
        let pixels = SDL_ConvertSurface(readback, SDL_PIXELFORMAT_RGBA128_FLOAT);
        SDL_DestroySurface(readback);
        assert!(!pixels.is_null());
        let mut out = Vec::new();
        for y in 0..(*pixels).h as usize {
            let row = std::slice::from_raw_parts(
                ((*pixels).pixels as *const u8)
                    .add(y * (*pixels).pitch as usize)
                    .cast::<f32>(),
                (*pixels).w as usize * 4,
            );
            out.extend_from_slice(row);
        }
        SDL_DestroySurface(pixels);
        SDL_SetRenderTarget(renderer, ptr::null_mut());
        out
    }
}

/// The sRGB encoding of a linear value: what an 8-bit display code is made of.
pub(in crate::stream::pyrowave) fn encode(linear: f32) -> f32 {
    let v = linear.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// The most the GPU picture may differ from the CPU one, as (largest, root-mean-square) of encoded
/// RGB. 10-bit pictures meet the GPU-wavelet tests' own bounds (one 8-bit code, 0.001 rms). The SDK
/// writes 8-bit pictures as R8 codes where the CPU path keeps floats, so each plane is rounded by up
/// to half a code (0.29 code rms) and the decoders agree to 1.1 codes (`pyrowave_sdk` tests); through
/// the YCbCr matrix that is 2.1 codes at most and 0.002 rms on the fixtures, hence the 8-bit bounds.
pub(in crate::stream::pyrowave) fn bounds(ten: bool) -> (f32, f64) {
    if ten {
        (1.0 / 255.0, 0.001)
    } else {
        (2.5 / 255.0, 0.0025)
    }
}

/// Largest, root-mean-square and signed mean (GPU minus CPU) difference of the colour channels, as
/// encoded 0..1 values.
pub(in crate::stream::pyrowave) fn compare(cpu: &[f32], gpu: &[f32]) -> (f32, f64, f64) {
    assert_eq!(cpu.len(), gpu.len());
    let (mut max, mut squares, mut sum, mut n) = (0.0f32, 0.0f64, 0.0f64, 0usize);
    for (c, g) in cpu.chunks(4).zip(gpu.chunks(4)) {
        for k in 0..3 {
            let signed = encode(g[k]) - encode(c[k]);
            max = max.max(signed.abs());
            squares += f64::from(signed).powi(2);
            sum += f64::from(signed);
            n += 1;
        }
    }
    (max, (squares / n as f64).sqrt(), sum / n as f64)
}

pub(in crate::stream::pyrowave) fn cpu_picture(
    renderer: *mut SDL_Renderer,
    case: &Case,
    data: &[u8],
    setup: VideoSetup,
    hdr: bool,
    ensure_sdl_texture: bool,
) -> Vec<f32> {
    let mut cpu = Pyrowave::cpu(case.width, case.height, case.full).unwrap();
    let output = cpu
        .frame(data, &mut || false)
        .unwrap_or_else(|e| panic!("CPU decode: {e:?}"));
    let mut texture = VideoTexture::default();
    texture.set_hdr_mode(hdr, None);
    upload_and_readback(
        renderer,
        &mut texture,
        &decoded(output, setup),
        ensure_sdl_texture,
    )
}

pub(in crate::stream::pyrowave) fn gpu_picture(
    renderer: *mut SDL_Renderer,
    gpu: &mut Pyrowave,
    data: &[u8],
    setup: VideoSetup,
    hdr: bool,
    ensure_sdl_texture: bool,
) -> Vec<f32> {
    let output = gpu
        .frame(data, &mut || false)
        .unwrap_or_else(|e| panic!("GPU decode: {e:?}"));
    assert!(
        matches!(output.picture, Picture::GpuPlanes { .. }),
        "the GPU decoder makes plane pictures"
    );
    let mut texture = VideoTexture::default();
    texture.set_hdr_mode(hdr, None);
    upload_and_readback(
        renderer,
        &mut texture,
        &decoded(output, setup),
        ensure_sdl_texture,
    )
}
