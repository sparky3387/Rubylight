//! The Linux GPU decode path against the CPU decoder, through the presenter (brief G3): the SDK
//! decodes into CPU plane buffers, `planes_gpu` uploads them to the renderer's SDL GPU device and
//! converts them; or, sharing that device (`zero_copy.rs`), it decodes into images there that
//! `planes_gpu` copies on the GPU. These need the SDK's library (`NIGHTJAR_PYROWAVE_SDK`, default
//! `~/nj-pyrowave-sdk`), a Vulkan device and SDL's offscreen video driver, so they are ignored; run
//! them one at a time: `cargo test -p nightjar-desktop -- --ignored --test-threads=1
//! stream::pyrowave::gpu_tests_unix`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use nightjar_core::session::VideoSetup;
use sdl3_sys::everything::*;

use super::tests::gpu_common::{self, Case, bounds, cases, compare, decoded, gpu_lock, setup};
use super::*;
use crate::stream::pipeline::Decoded;
use crate::stream::present::VideoTexture;
use crate::stream::pyrowave_sdk::Api;
use crate::stream::pyrowave_sdk::zero_copy::PlaneHandoff;

fn sdk() -> Arc<Api> {
    gpu_common::load_sdk(
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("nj-pyrowave-sdk"),
        "scripts/build-pyrowave-sdk.sh",
    )
}

/// A hidden window with the "gpu" renderer on SDL's offscreen video driver, the presenter's own
/// kind of device when nothing shows the picture. With `share`, the renderer asks for the
/// decoder's Vulkan features, as the client's does when the SDK is beside it.
struct Rig {
    window: *mut SDL_Window,
    renderer: *mut SDL_Renderer,
}

impl Rig {
    fn new() -> Self {
        Self::with(true)
    }

    fn with(share: bool) -> Self {
        // SAFETY: Plain SDL calls on objects made here.
        unsafe {
            SDL_SetHint(SDL_HINT_VIDEO_DRIVER, c"offscreen".as_ptr());
            assert!(SDL_Init(SDL_INIT_VIDEO), "{}", crate::sdl::error());
            let window =
                SDL_CreateWindow(c"PyroWave GPU decode".as_ptr(), 640, 360, SDL_WINDOW_HIDDEN);
            let renderer = crate::sdl::create_renderer_for(window, true, share, false);
            assert!(!renderer.is_null(), "{}", crate::sdl::error());
            assert_eq!(
                crate::sdl::renderer_name(renderer),
                "gpu",
                "the presenter's GPU path needs the SDL GPU renderer"
            );
            Self { window, renderer }
        }
    }

    /// The renderer's SDL GPU device.
    fn device(&self) -> *mut std::ffi::c_void {
        crate::sdl::renderer_pointer(self.renderer, SDL_PROP_RENDERER_GPU_DEVICE_POINTER)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // SAFETY: Objects made in `new`.
        unsafe {
            SDL_DestroyRenderer(self.renderer);
            SDL_DestroyWindow(self.window);
            SDL_Quit();
        }
    }
}

fn gpu_decoder(case: &Case, slots: usize) -> Pyrowave {
    let config = GpuConfig {
        width: case.width as u32,
        height: case.height as u32,
        chroma444: case.full,
        ten_bit: case.ten,
        slots,
    };
    let decoder =
        GpuDecoder::with_api(sdk(), config).unwrap_or_else(|e| panic!("GPU decoder: {e}"));
    Pyrowave::Gpu(Box::new(GpuStream::with_decoder(decoder)))
}

/// The decoder on the renderer's own device, its planes images there, sampled in place by the
/// presenter (the default).
fn shared_decoder(rig: &Rig, case: &Case, slots: usize) -> Pyrowave {
    shared_decoder_with(rig, case, slots, PlaneHandoff::Sample)
}

/// `shared_decoder` with the planes read as `handoff` says.
fn shared_decoder_with(rig: &Rig, case: &Case, slots: usize, handoff: PlaneHandoff) -> Pyrowave {
    let config = GpuConfig {
        width: case.width as u32,
        height: case.height as u32,
        chroma444: case.full,
        ten_bit: case.ten,
        slots,
    };
    let decoder = GpuDecoder::share_with(sdk(), rig.device(), config, false, handoff)
        .unwrap_or_else(|e| panic!("the decoder cannot share the renderer's device: {e}"));
    assert_eq!(
        decoder.images().map(|images| images.handoff()),
        Some(handoff)
    );
    assert_eq!(
        decoder.slot_count(),
        handoff.sets(slots),
        "sampling in place makes a set more"
    );
    Pyrowave::Gpu(Box::new(GpuStream::with_decoder(decoder)))
}

/// Uploads `decoded` the way the presenter does and reads the texture back as RGBA32F.
fn present(rig: &Rig, texture: &mut VideoTexture, decoded: &Decoded) -> Vec<f32> {
    gpu_common::upload_and_readback(rig.renderer, texture, decoded, true)
}

/// The most the GPU picture may be brighter or darker than the CPU one on average (encoded RGB).
const MEAN_LIMIT: f64 = 0.25 / 255.0;

fn cpu_picture(rig: &Rig, case: &Case, setup: VideoSetup, hdr: bool) -> Vec<f32> {
    gpu_common::cpu_picture(rig.renderer, case, case.bin, setup, hdr, true)
}

fn gpu_picture(
    rig: &Rig,
    gpu: &mut Pyrowave,
    case: &Case,
    setup: VideoSetup,
    hdr: bool,
) -> Vec<f32> {
    gpu_common::gpu_picture(rig.renderer, gpu, case.bin, setup, hdr, true)
}

#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn the_gpu_picture_matches_the_cpu_picture_on_the_fixtures() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    for (n, case) in cases().iter().enumerate() {
        let mut gpu = gpu_decoder(case, 2);
        for range in [0, 1] {
            let setup = setup(case.width, case.height, case.full, case.ten, range);
            let (max, rms, mean) = compare(
                &cpu_picture(&rig, case, setup, false),
                &gpu_picture(&rig, &mut gpu, case, setup, false),
            );
            println!(
                "fixture {n} ({}x{} 444={} 10-bit={} range={range}): max {:.5} ({:.2} codes), rms {rms:.6}, mean {:+.2e} (encoded RGB, GPU against CPU)",
                case.width,
                case.height,
                case.full,
                case.ten,
                max,
                max * 255.0,
                mean
            );
            let (limit, rms_limit) = bounds(case.ten);
            assert!(
                max < limit && rms < rms_limit,
                "fixture {n} range {range}: GPU picture differs from the CPU picture: max {max} (limit {limit}), rms {rms} (limit {rms_limit})"
            );
            assert!(
                mean.abs() < MEAN_LIMIT,
                "fixture {n} range {range}: the GPU picture is {mean:+.2e} off the CPU picture on average (limit {MEAN_LIMIT:.2e})"
            );
        }
    }
}

#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn a_sequence_of_pictures_reuses_the_plane_sets_and_stays_the_cpu_picture() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    let case = &cases()[1];
    let mut gpu = gpu_decoder(case, 2);
    let setup = setup(case.width, case.height, case.full, case.ten, 0);
    let cpu = cpu_picture(&rig, case, setup, false);
    // More pictures than plane sets: each one is presented, which gives its set back.
    for round in 0..6 {
        let (max, rms, mean) = compare(&cpu, &gpu_picture(&rig, &mut gpu, case, setup, false));
        let (limit, rms_limit) = bounds(case.ten);
        assert!(
            max < limit && rms < rms_limit && mean.abs() < MEAN_LIMIT,
            "picture {round}: max {max}, rms {rms}, mean {mean:+.2e}"
        );
    }
}

/// The most the zero-copy picture may differ from the readback one (encoded RGB): the same SDK
/// decodes the same records into the same planes, so only rounding may differ.
const SAME_LIMIT: f32 = 0.5 / 255.0;

#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn the_zero_copy_picture_is_the_readback_picture_on_the_fixtures() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    for (n, case) in cases().iter().enumerate() {
        let mut readback = gpu_decoder(case, 2);
        let mut shared = shared_decoder(&rig, case, 2);
        for range in [0, 1] {
            let setup = setup(case.width, case.height, case.full, case.ten, range);
            let read = gpu_picture(&rig, &mut readback, case, setup, false);
            let zero = gpu_picture(&rig, &mut shared, case, setup, false);
            let (max, rms, mean) = compare(&read, &zero);
            println!(
                "fixture {n} ({}x{} 444={} 10-bit={} range={range}): zero-copy against readback max {max:.6}, rms {rms:.7}, mean {mean:+.2e}",
                case.width, case.height, case.full, case.ten
            );
            assert!(
                max <= SAME_LIMIT,
                "fixture {n} range {range}: the zero-copy picture differs from the readback one by {max}"
            );
            let (max, rms, mean) = compare(&cpu_picture(&rig, case, setup, false), &zero);
            let (limit, rms_limit) = bounds(case.ten);
            assert!(
                max < limit && rms < rms_limit && mean.abs() < MEAN_LIMIT,
                "fixture {n} range {range}: against the CPU picture max {max}, rms {rms}, mean {mean:+.2e}"
            );
        }
    }
}

/// More pictures than plane sets: each set goes back to the decoder with the value its copy
/// signalled, and the decode into it waits for that on the GPU, so no picture shows the next one.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn a_sequence_of_zero_copy_pictures_reuses_the_plane_sets_after_their_copies() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    let case = &cases()[0];
    let mut gpu = shared_decoder(&rig, case, 2);
    let setup = setup(case.width, case.height, case.full, case.ten, 0);
    let cpu = cpu_picture(&rig, case, setup, false);
    for round in 0..6 {
        let (max, rms, mean) = compare(&cpu, &gpu_picture(&rig, &mut gpu, case, setup, false));
        let (limit, rms_limit) = bounds(case.ten);
        assert!(
            max < limit && rms < rms_limit && mean.abs() < MEAN_LIMIT,
            "picture {round}: max {max}, rms {rms}, mean {mean:+.2e}"
        );
    }
    let Pyrowave::Gpu(stream) = &gpu else {
        unreachable!()
    };
    // Each picture's presenter gave its set back when it went (value n for picture n); the set
    // handed out first is the one given back longest ago, that of picture 6 - sets + 1.
    let sets = stream.planes().config().slots as u64;
    let (_, after) = stream.planes().acquire().unwrap();
    assert!(
        after > 6 - sets,
        "the set waits for the last read of the picture that held it before: {after} with {sets} sets"
    );
}

/// A stream through one presenter, as the client runs it, sampling the decoder's images in place:
/// the shown picture's set stays out of the decoder's pool until the next picture replaces it,
/// every picture is the CPU picture although the ring is reused several times, and the end of
/// the stream gives every set back.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn sampled_in_place_pictures_hold_their_set_until_the_next_one_replaces_it() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    for case in &cases() {
        let mut gpu = shared_decoder(&rig, case, 2);
        let setup = setup(case.width, case.height, case.full, case.ten, 0);
        let cpu = cpu_picture(&rig, case, setup, false);
        let mut texture = VideoTexture::default();
        texture.set_hdr_mode(false, None);
        let sets = {
            let Pyrowave::Gpu(stream) = &gpu else {
                unreachable!()
            };
            stream.planes().config().slots
        };
        for round in 0..3 * sets {
            let output = gpu
                .frame(case.bin, &mut || false)
                .unwrap_or_else(|e| panic!("GPU decode: {e:?}"));
            let picture = present(&rig, &mut texture, &decoded(output, setup));
            let (max, rms, mean) = compare(&cpu, &picture);
            let (limit, rms_limit) = bounds(case.ten);
            assert!(
                max < limit && rms < rms_limit && mean.abs() < MEAN_LIMIT,
                "{}x{} picture {round}: max {max}, rms {rms}, mean {mean:+.2e}",
                case.width,
                case.height
            );
            let Pyrowave::Gpu(stream) = &gpu else {
                unreachable!()
            };
            assert_eq!(
                stream.planes().free_count(),
                sets - 1,
                "picture {round}: only the shown picture's set is held (its decoded picture is gone)"
            );
        }
        texture.destroy();
        let Pyrowave::Gpu(stream) = &gpu else {
            unreachable!()
        };
        assert_eq!(
            stream.planes().free_count(),
            sets,
            "the end of the stream gives the shown set back"
        );
    }
}

/// Sampling in place draws what the copy drew, on every fixture.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn the_sampled_picture_is_the_copied_picture_on_the_fixtures() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    for (n, case) in cases().iter().enumerate() {
        let mut copied = shared_decoder_with(&rig, case, 2, PlaneHandoff::Copy);
        let mut sampled = shared_decoder_with(&rig, case, 2, PlaneHandoff::Sample);
        for range in [0, 1] {
            let setup = setup(case.width, case.height, case.full, case.ten, range);
            let (max, rms, mean) = compare(
                &gpu_picture(&rig, &mut copied, case, setup, false),
                &gpu_picture(&rig, &mut sampled, case, setup, false),
            );
            println!(
                "fixture {n} range {range}: sampled against copied max {max:.6}, rms {rms:.7}, mean {mean:+.2e}"
            );
            assert!(
                max <= SAME_LIMIT,
                "fixture {n} range {range}: the sampled picture differs from the copied one by {max}"
            );
        }
    }
}

/// The presenter's pass changes with the way the next decoder's planes are read, and gives the
/// set it held back to the decoder it came from.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn a_new_decoder_takes_the_pass_over_and_the_old_one_gets_its_set_back() {
    let _lock = gpu_lock();
    let rig = Rig::new();
    let case = &cases()[0];
    let setup = setup(case.width, case.height, case.full, case.ten, 0);
    let cpu = cpu_picture(&rig, case, setup, false);
    let mut texture = VideoTexture::default();
    texture.set_hdr_mode(false, None);
    let mut first = shared_decoder_with(&rig, case, 2, PlaneHandoff::Sample);
    let output = first.frame(case.bin, &mut || false).unwrap();
    present(&rig, &mut texture, &decoded(output, setup));
    for handoff in [PlaneHandoff::Copy, PlaneHandoff::Sample] {
        let mut next = shared_decoder_with(&rig, case, 2, handoff);
        let output = next.frame(case.bin, &mut || false).unwrap();
        let (max, ..) = compare(&cpu, &present(&rig, &mut texture, &decoded(output, setup)));
        assert!(max < bounds(case.ten).0, "{handoff:?}: {max}");
        let Pyrowave::Gpu(stream) = &first else {
            unreachable!()
        };
        assert_eq!(
            stream.planes().free_count(),
            stream.planes().config().slots,
            "the first decoder has all its sets back"
        );
        first = next;
    }
}

/// With the setting on, the decodes run on a separate compute queue where the GPU has one,
/// on the renderer's device (the queue SDL made for them) and on the SDK's own, and every picture
/// is the graphics queue's, over more pictures than plane sets.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn the_compute_queue_decodes_the_pictures_of_the_graphics_queue() {
    use crate::stream::pyrowave_sdk::queue;
    let _lock = gpu_lock();
    // The renderer's device gets the compute queue only with the setting on when it is made.
    queue::use_async_compute(true);
    let rig = Rig::new();
    queue::use_async_compute(false);
    for (n, case) in cases().iter().enumerate() {
        let config = GpuConfig {
            width: case.width as u32,
            height: case.height as u32,
            chroma444: case.full,
            ten_bit: case.ten,
            slots: 2,
        };
        let setup = setup(case.width, case.height, case.full, case.ten, 0);
        let pictures = |decoder: GpuDecoder| {
            let mut gpu = Pyrowave::Gpu(Box::new(GpuStream::with_decoder(decoder)));
            (0..4)
                .map(|_| gpu_picture(&rig, &mut gpu, case, setup, false))
                .collect::<Vec<_>>()
        };
        let graphics =
            GpuDecoder::share(sdk(), rig.device(), config, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            !graphics.decode_queue().is_compute(),
            "{}",
            graphics.decode_queue().line()
        );
        let reference = pictures(graphics);
        let shared =
            GpuDecoder::share(sdk(), rig.device(), config, true).unwrap_or_else(|e| panic!("{e}"));
        println!("fixture {n}: zero-copy {}", shared.decode_queue().line());
        let shared = pictures(shared);
        let own = GpuDecoder::with_queue(sdk(), config, true).unwrap_or_else(|e| panic!("{e}"));
        println!("fixture {n}: readback {}", own.decode_queue().line());
        let own = pictures(own);
        for (kind, run) in [("zero-copy", &shared), ("readback", &own)] {
            for (round, picture) in run.iter().enumerate() {
                let (max, _, _) = compare(&reference[round], picture);
                assert!(
                    max <= SAME_LIMIT,
                    "fixture {n} {kind} picture {round}: the compute queue's picture differs from the graphics queue's by {max}"
                );
            }
        }
    }
}

/// A renderer made without the decoder's features cannot be shared, and says so.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn a_renderer_made_without_the_features_is_not_shared() {
    let _lock = gpu_lock();
    let rig = Rig::with(false);
    let config = GpuConfig {
        width: 128,
        height: 128,
        chroma444: false,
        ten_bit: false,
        slots: 2,
    };
    let error = GpuDecoder::share(sdk(), rig.device(), config, false)
        .map(drop)
        .unwrap_err();
    assert!(
        error.contains("created without the decoders' features"),
        "{error}"
    );
}

/// The frame container `push_container` reads: the packet count, then each packet's size and bytes.
fn container(packets: &[Vec<u8>]) -> Vec<u8> {
    let mut out = (packets.len() as u32).to_le_bytes().to_vec();
    for packet in packets {
        out.extend_from_slice(&(packet.len() as u32).to_le_bytes());
        out.extend_from_slice(packet);
    }
    out
}

/// The process's CPU time (all threads, user and system), in seconds.
fn cpu_seconds() -> f64 {
    // SAFETY: getrusage fills the struct.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

/// The readback against zero-copy through the stream and the presenter: per frame, the time from
/// the frame to its planes being final (`frame`: push, decode, and the readback), the presenter's
/// CPU time to copy or upload them and queue the conversion (`upload`), the process's CPU time and
/// the wall time. Synthetic 4:2:0 frames at 0.3 byte per pixel, as `decode_timing_at_1080p_1440p_and_4k`.
#[test]
#[ignore = "needs the PyroWave SDK, a Vulkan device and SDL's offscreen driver"]
fn zero_copy_against_readback_timing_at_1080p_and_4k() {
    use crate::stream::pyrowave_sdk::tests::{percentile, record_pool, synthetic_frame};
    let _lock = gpu_lock();
    let rig = Rig::new();
    let pool = record_pool();
    let (warmup, frames) = (30, 300);
    for (name, width, height) in [("1080p", 1920usize, 1080usize), ("4K", 3840, 2160)] {
        let data: Vec<Vec<u8>> = (0..8)
            .map(|s| {
                container(&synthetic_frame(
                    &pool,
                    width,
                    height,
                    false,
                    width * height * 3 / 10,
                    s,
                ))
            })
            .collect();
        let setup = setup(width, height, false, false, 0);
        for zero_copy in [false, true] {
            let config = GpuConfig {
                width: width as u32,
                height: height as u32,
                chroma444: false,
                ten_bit: false,
                slots: 3,
            };
            let decoder = if zero_copy {
                GpuDecoder::share(sdk(), rig.device(), config, false)
            } else {
                GpuDecoder::with_api(sdk(), config)
            };
            let mut gpu = Pyrowave::Gpu(Box::new(GpuStream::with_decoder(
                decoder.unwrap_or_else(|e| panic!("{e}")),
            )));
            let mut texture = VideoTexture::default();
            texture.set_hdr_mode(false, None);
            let (mut decode, mut upload) = (Vec::new(), Vec::new());
            let (mut cpu, mut wall) = (0.0, Instant::now());
            for i in 0..warmup + frames {
                if i == warmup {
                    (cpu, wall) = (cpu_seconds(), Instant::now());
                }
                let start = Instant::now();
                let output = gpu
                    .frame(&data[i % data.len()], &mut || false)
                    .unwrap_or_else(|e| panic!("frame {i}: {e:?}"));
                let ready = start.elapsed();
                let picture = decoded(output, setup);
                let start = Instant::now();
                assert!(
                    texture.upload(rig.renderer, &picture),
                    "upload failed: {:?}",
                    texture.failure
                );
                let uploaded = start.elapsed();
                // As the window does: SDL submits the renderer's commands only when it presents, and
                // until then every plane texture they sample stays in use, so each copy or upload
                // cycles to a new one until device memory runs out. Without a swapchain nothing
                // bounds the GPU's backlog either, so the wait stands in for the display's pace.
                // SAFETY: The rig's live renderer and its device.
                unsafe {
                    SDL_RenderPresent(rig.renderer);
                    SDL_WaitForGPUIdle(rig.device().cast());
                }
                if i >= warmup {
                    decode.push(ready.as_secs_f64() * 1000.0);
                    upload.push(uploaded.as_secs_f64() * 1000.0);
                }
            }
            // SAFETY: The renderer's live device.
            unsafe { SDL_WaitForGPUIdle(rig.device().cast()) };
            let (cpu, wall) = (
                (cpu_seconds() - cpu) * 1000.0 / frames as f64,
                wall.elapsed().as_secs_f64() * 1000.0 / frames as f64,
            );
            println!(
                "{name} {}: frame to final planes p50 {:.3} ms p95 {:.3} ms; presenter copy or upload p50 {:.3} ms p95 {:.3} ms; CPU {cpu:.2} ms/frame; wall {wall:.2} ms/frame",
                if zero_copy { "zero-copy" } else { "readback" },
                percentile(&mut decode.clone(), 50),
                percentile(&mut decode, 95),
                percentile(&mut upload.clone(), 50),
                percentile(&mut upload, 95),
            );
        }
    }
}
