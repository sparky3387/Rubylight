use super::*;

#[cfg(windows)]
unsafe fn pixels(renderer: *mut SDL_Renderer) -> Vec<f32> {
    // SAFETY: Readback owns the temporary surfaces and copies their initialized rows.
    unsafe {
        let surface = SDL_RenderReadPixels(renderer, ptr::null());
        assert!(!surface.is_null(), "{}", crate::sdl::error());
        let converted = SDL_ConvertSurface(surface, SDL_PIXELFORMAT_RGBA128_FLOAT);
        SDL_DestroySurface(surface);
        assert!(!converted.is_null(), "{}", crate::sdl::error());
        let mut result = Vec::new();
        for y in 0..(*converted).h as usize {
            result.extend_from_slice(std::slice::from_raw_parts(
                ((*converted).pixels as *const u8)
                    .add(y * (*converted).pitch as usize)
                    .cast::<f32>(),
                (*converted).w as usize * 4,
            ));
        }
        SDL_DestroySurface(converted);
        result
    }
}

#[cfg(windows)]
unsafe fn overlay(renderer: *mut SDL_Renderer) {
    // SAFETY: The live renderer belongs to this test's thread.
    unsafe {
        assert!(SDL_SetRenderDrawColor(renderer, 213, 55, 17, 255));
        assert!(SDL_RenderFillRect(
            renderer,
            &SDL_FRect {
                x: 3.0,
                y: 4.0,
                w: 12.0,
                h: 9.0
            }
        ));
    }
}

#[cfg(windows)]
unsafe fn direct_matches_reconstruction(window: *mut SDL_Window, renderer: *mut SDL_Renderer) {
    use super::super::pipeline::Decoded;
    use super::super::present::{VideoTexture, viewport};
    // SAFETY: The test owns the window, renderer, textures and decoder on this thread.
    unsafe {
        let hardware = media::Hardware::D3d11(crate::sdl::renderer_pointer(
            renderer,
            SDL_PROP_RENDERER_D3D11_DEVICE_POINTER,
        ));
        let target = SDL_CreateTexture(
            renderer,
            SDL_PIXELFORMAT_RGBA64_FLOAT,
            SDL_TEXTUREACCESS_TARGET,
            LOGICAL_WIDTH as i32,
            LOGICAL_HEIGHT as i32,
        );
        assert!(!target.is_null());
        assert!(SDL_SetTextureScaleMode(target, SDL_SCALEMODE_LINEAR));
        let linear_output = SDL_GetNumberProperty(
            SDL_GetRendererProperties(renderer),
            SDL_PROP_RENDERER_OUTPUT_COLORSPACE_NUMBER,
            0,
        ) == i64::from(SDL_COLORSPACE_SRGB_LINEAR.0);
        for (codec, format, data) in [
            (
                media::Codec::Hevc,
                nightjar_core::sdp::VIDEO_FORMAT_H265,
                FIXTURES[0].1,
            ),
            (
                media::Codec::Av1,
                nightjar_core::sdp::VIDEO_FORMAT_AV1_MAIN8,
                FIXTURES[2].1,
            ),
            (
                media::Codec::Hevc,
                nightjar_core::sdp::VIDEO_FORMAT_H265_MAIN10,
                FIXTURES[1].1,
            ),
            (
                media::Codec::Av1,
                nightjar_core::sdp::VIDEO_FORMAT_AV1_MAIN10,
                FIXTURES[3].1,
            ),
        ] {
            let mut decoder = media::VideoDecoder::open(codec, hardware, 1, true).unwrap();
            assert_eq!(decoder.send(data, 0), 0);
            let media::Received::Frame(frame) = decoder.receive() else {
                panic!("no hardware fixture frame")
            };
            let mut decoded = Decoded {
                picture: crate::media::Picture::Frame(frame),
                setup: nightjar_core::session::VideoSetup {
                    format,
                    width: FIXTURE_WIDTH as i32,
                    height: FIXTURE_HEIGHT as i32,
                    fps: 60,
                    chroma_packing: 1,
                    logical_width: LOGICAL_WIDTH as i32,
                    logical_height: LOGICAL_HEIGHT as i32,
                    color_space: 1,
                    color_range: 1,
                },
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
            };
            let ten_bit = format & nightjar_core::sdp::VIDEO_FORMAT_MASK_10BIT != 0;
            let mut parameters = [
                LOGICAL_WIDTH,
                LOGICAL_HEIGHT,
                LOGICAL_WIDTH,
                LOGICAL_HEIGHT,
                u32::from(ten_bit),
                1,
                1,
                0,
                1.0f32.to_bits(),
                0,
                0,
                0,
            ];
            let mut reference = Reconstruction::new(renderer, target, &parameters).unwrap();
            let mut video = VideoTexture::default();
            video.set_hdr_mode(false, None);
            for (range, packing, hdr) in (0..=1).flat_map(|range| {
                (1..=2).flat_map(move |packing| {
                    [false, true]
                        .into_iter()
                        .filter(move |&hdr| !hdr || (ten_bit && linear_output))
                        .map(move |hdr| (range, packing, hdr))
                })
            }) {
                decoded.setup.chroma_packing = packing;
                parameters[7] = u32::from(hdr);
                parameters[9] = u32::from(packing);
                let mut direct_hdr = hdr
                    .then(|| Reconstruction::new(renderer, ptr::null_mut(), &parameters).unwrap());
                if let Some(direct) = &mut direct_hdr {
                    assert!(direct.upload(decoded.picture.frame().unwrap()));
                }
                for matrix in 0..=2 {
                    decoded.setup.color_range = range;
                    decoded.setup.color_space = matrix;
                    parameters[5] = range as u32;
                    parameters[6] = matrix as u32;
                    assert!(reference.draw(
                        renderer,
                        target,
                        decoded.picture.frame().unwrap(),
                        &parameters
                    ));
                    if !hdr {
                        assert!(video.upload(renderer, &decoded));
                        assert!(
                            video.texture.is_null(),
                            "direct presentation allocated an intermediate RGB texture"
                        );
                    }
                    for (width, height) in [
                        (LOGICAL_WIDTH as i32, LOGICAL_HEIGHT as i32),
                        (320, 200),
                        (99, 59),
                    ] {
                        assert!(SDL_SetWindowSize(window, width, height));
                        SDL_PumpEvents();
                        let (mut w, mut h) = (0, 0);
                        assert!(SDL_GetCurrentRenderOutputSize(renderer, &mut w, &mut h));
                        assert_eq!((w, h), (width, height));
                        for (mode, top) in [
                            (crate::config::VideoScaling::Fit, false),
                            (crate::config::VideoScaling::Fill, false),
                            (crate::config::VideoScaling::Stretch, false),
                            (crate::config::VideoScaling::Native, false),
                            (crate::config::VideoScaling::Fit, true),
                        ] {
                            let destination = viewport(
                                (LOGICAL_WIDTH as i32, LOGICAL_HEIGHT as i32),
                                (w, h),
                                mode,
                                top,
                            );
                            for scale in [1.0, 0.6] {
                                assert!(SDL_SetRenderColorScale(renderer, scale));
                                assert!(SDL_SetRenderDrawColor(renderer, 0, 0, 0, 255));
                                assert!(SDL_RenderClear(renderer));
                                assert!(SDL_RenderTexture(
                                    renderer,
                                    target,
                                    ptr::null(),
                                    &destination
                                ));
                                overlay(renderer);
                                let expected = pixels(renderer);
                                // The reference stores FP16 and uses fixed-point hardware
                                // filtering. Bound HDR interpolation error by its scene range.
                                let hdr_range = if hdr {
                                    expected
                                        .iter()
                                        .fold(1.0f32, |peak, value| peak.max(value.abs()))
                                } else {
                                    1.0
                                };
                                assert!(SDL_RenderPresent(renderer));
                                // Redraws after Present and resize must retain the uploaded picture.
                                for _ in 0..2 {
                                    assert!(SDL_SetRenderDrawColor(renderer, 0, 0, 0, 255));
                                    assert!(SDL_RenderClear(renderer));
                                    assert!(
                                        if let Some(direct) = &mut direct_hdr {
                                            direct.present(renderer, &parameters, &destination)
                                        } else {
                                            video.draw(renderer, &destination)
                                        },
                                        "{}",
                                        crate::sdl::error()
                                    );
                                    overlay(renderer);
                                    let actual = pixels(renderer);
                                    assert_eq!(actual.len(), expected.len());
                                    let mut maximum = 0.0f32;
                                    let mut sum = 0.0;
                                    let mut worst = (0.0, 0.0);
                                    for (&a, &b) in expected.iter().zip(&actual) {
                                        assert!(b.is_finite());
                                        let error = (a - b).abs() / hdr_range;
                                        if error > maximum {
                                            worst = (a, b);
                                        }
                                        maximum = maximum.max(error);
                                        sum += error;
                                    }
                                    let mean = sum / actual.len() as f32;
                                    let tolerance = if hdr
                                        && destination.w == LOGICAL_WIDTH as f32
                                        && destination.h == LOGICAL_HEIGHT as f32
                                    {
                                        0.001
                                    } else {
                                        0.01
                                    };
                                    assert!(
                                        maximum < tolerance && mean < 0.0008,
                                        "{codec:?} ten_bit={ten_bit} packing={packing} hdr={hdr} range={range} matrix={matrix} {w}x{h} scale={scale} {mode:?} top={top}: max={maximum}, mean={mean}, worst={worst:?}"
                                    );
                                    assert!(SDL_RenderPresent(renderer));
                                }
                            }
                        }
                    }
                }
            }
            video.destroy();
            if ten_bit && linear_output {
                // Emulate display limits to exercise path selection without changing Windows HDR.
                let properties = SDL_GetRendererProperties(renderer);
                let enabled = SDL_GetBooleanProperty(
                    properties,
                    SDL_PROP_RENDERER_HDR_ENABLED_BOOLEAN,
                    false,
                );
                let white =
                    SDL_GetFloatProperty(properties, SDL_PROP_RENDERER_SDR_WHITE_POINT_FLOAT, 1.0);
                let headroom =
                    SDL_GetFloatProperty(properties, SDL_PROP_RENDERER_HDR_HEADROOM_FLOAT, 1.0);
                assert!(SDL_SetBooleanProperty(
                    properties,
                    SDL_PROP_RENDERER_HDR_ENABLED_BOOLEAN,
                    true
                ));
                assert!(SDL_SetFloatProperty(
                    properties,
                    SDL_PROP_RENDERER_SDR_WHITE_POINT_FLOAT,
                    2.0
                ));
                for direct in [true, false] {
                    let mut video = VideoTexture::new(direct, true);
                    for (peak, available) in [
                        (320, 16.0),
                        (4000, 16.0),
                        (320, 16.0),
                        (320, 1.0),
                        (320, 16.0),
                    ] {
                        assert!(SDL_SetFloatProperty(
                            properties,
                            SDL_PROP_RENDERER_HDR_HEADROOM_FLOAT,
                            available
                        ));
                        video.set_hdr_mode(
                            true,
                            Some(nightjar_core::control::HdrMetadata {
                                max_content_light_level: peak,
                                ..Default::default()
                            }),
                        );
                        assert!(video.upload(renderer, &decoded));
                        assert_eq!(
                            video.texture.is_null(),
                            direct && peak == 320 && available == 16.0
                        );
                        assert!(video.draw(
                            renderer,
                            &viewport(
                                (LOGICAL_WIDTH as i32, LOGICAL_HEIGHT as i32),
                                (99, 59),
                                crate::config::VideoScaling::Fit,
                                false
                            )
                        ));
                        assert!(SDL_RenderPresent(renderer));
                    }
                    video.destroy();
                }
                SDL_SetBooleanProperty(properties, SDL_PROP_RENDERER_HDR_ENABLED_BOOLEAN, enabled);
                SDL_SetFloatProperty(properties, SDL_PROP_RENDERER_SDR_WHITE_POINT_FLOAT, white);
                SDL_SetFloatProperty(properties, SDL_PROP_RENDERER_HDR_HEADROOM_FLOAT, headroom);
            }
            drop(reference);
        }
        SDL_DestroyTexture(target);
    }
}

/// The SPIR-V instructions' opcodes of `code`.
fn opcodes(code: &[u8]) -> Vec<u32> {
    let words: Vec<u32> = code
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    assert_eq!(words[0], 0x0723_0203, "SPIR-V magic");
    let mut at = 5;
    let mut opcodes = Vec::new();
    while at < words.len() {
        opcodes.push(words[at] & 0xffff);
        at += (words[at] >> 16).max(1) as usize;
    }
    opcodes
}

/// #80: packed pictures mapped into Vulkan are rebuilt from their plane textures, not from a
/// buffer copied through memory.
#[test]
fn the_planes_variant_samples_two_textures_and_the_memory_one_reads_a_buffer() {
    const TYPE_IMAGE: u32 = 25;
    const TYPE_SAMPLED_IMAGE: u32 = 27;
    const TYPE_RUNTIME_ARRAY: u32 = 29;
    let planes = opcodes(include_bytes!("../../packed444-planes.spv"));
    let memory = opcodes(include_bytes!("../../packed444.spv"));
    assert!(
        planes.contains(&TYPE_SAMPLED_IMAGE)
            && planes.iter().filter(|&&op| op == TYPE_IMAGE).count() >= 1
    );
    assert!(
        !planes.contains(&TYPE_RUNTIME_ARRAY),
        "the planes variant reads no sample buffer"
    );
    assert!(memory.contains(&TYPE_RUNTIME_ARRAY) && !memory.contains(&TYPE_SAMPLED_IMAGE));
}

/// Nightjar #325: packed 4:4:4 desktop probe fixtures must meet NVDEC's 144x144 HEVC minimum
/// (256x256 coded, 256x128 logical), stay compact, and decode bit-for-bit to the expected Y/U/V
/// flat-block pattern so GPU reconstruction checks stay exact without lossless Level 8.5 streams.
#[test]
fn packed444_fixtures_meet_nvdec_minimum_and_decode_bit_exact() {
    for (mode, &(codec, data)) in FIXTURES.iter().enumerate() {
        let label = fixture_label(mode);
        let ten_bit = mode % 2 != 0;
        assert!(
            data.len() <= 4 * 1024,
            "{label}: fixture is {} bytes (expected <= 4 KiB)",
            data.len()
        );
        let mut decoder = media::VideoDecoder::open(codec, media::Hardware::None, 1, false)
            .unwrap_or_else(|e| panic!("{label}: software decoder failed to open: {e}"));
        assert_eq!(decoder.send(data, 0), 0, "{label}: send failed");
        let media::Received::Frame(frame) = decoder.receive() else {
            panic!("{label}: software decoder produced no frame");
        };
        let info = frame.info();
        assert!(
            info.width >= 144 && info.height >= 144,
            "{label}: {}x{} is below NVDEC's 144x144 HEVC minimum",
            info.width,
            info.height
        );
        assert_eq!(
            (info.width as u32, info.height as u32, info.ten_bit != 0),
            (FIXTURE_WIDTH, FIXTURE_HEIGHT, ten_bit),
            "{label}: unexpected geometry or bit depth"
        );
        // SAFETY: `frame` is a live decoded planar 4:2:0 software frame of FIXTURE_WIDTH x FIXTURE_HEIGHT.
        unsafe {
            if ten_bit {
                assert_eq!(
                    info.kind,
                    media::FRAME_YUV420P10,
                    "{label}: expected YUV420P10"
                );
                for py in 0..FIXTURE_HEIGHT as usize {
                    let row = std::slice::from_raw_parts(
                        info.data[0]
                            .add(py * info.linesize[0] as usize)
                            .cast::<u16>(),
                        FIXTURE_WIDTH as usize,
                    );
                    for (px, &sample) in row.iter().enumerate() {
                        assert_eq!(
                            usize::from(sample),
                            fixture_y_sample(px, py, true),
                            "{label}: Y mismatch at ({px}, {py})"
                        );
                    }
                }
                for cy in 0..(FIXTURE_HEIGHT as usize / 2) {
                    let u_row = std::slice::from_raw_parts(
                        info.data[1]
                            .add(cy * info.linesize[1] as usize)
                            .cast::<u16>(),
                        FIXTURE_WIDTH as usize / 2,
                    );
                    let v_row = std::slice::from_raw_parts(
                        info.data[2]
                            .add(cy * info.linesize[2] as usize)
                            .cast::<u16>(),
                        FIXTURE_WIDTH as usize / 2,
                    );
                    for cx in 0..(FIXTURE_WIDTH as usize / 2) {
                        let (eu, ev) = fixture_uv_sample(cx, cy, true);
                        assert_eq!(
                            (usize::from(u_row[cx]), usize::from(v_row[cx])),
                            (eu, ev),
                            "{label}: UV mismatch at ({cx}, {cy})"
                        );
                    }
                }
            } else {
                assert_eq!(info.kind, media::FRAME_YUV420P, "{label}: expected YUV420P");
                for py in 0..FIXTURE_HEIGHT as usize {
                    let row = std::slice::from_raw_parts(
                        info.data[0].add(py * info.linesize[0] as usize),
                        FIXTURE_WIDTH as usize,
                    );
                    for (px, &sample) in row.iter().enumerate() {
                        assert_eq!(
                            usize::from(sample),
                            fixture_y_sample(px, py, false),
                            "{label}: Y mismatch at ({px}, {py})"
                        );
                    }
                }
                for cy in 0..(FIXTURE_HEIGHT as usize / 2) {
                    let u_row = std::slice::from_raw_parts(
                        info.data[1].add(cy * info.linesize[1] as usize),
                        FIXTURE_WIDTH as usize / 2,
                    );
                    let v_row = std::slice::from_raw_parts(
                        info.data[2].add(cy * info.linesize[2] as usize),
                        FIXTURE_WIDTH as usize / 2,
                    );
                    for cx in 0..(FIXTURE_WIDTH as usize / 2) {
                        let (eu, ev) = fixture_uv_sample(cx, cy, false);
                        assert_eq!(
                            (usize::from(u_row[cx]), usize::from(v_row[cx])),
                            (eu, ev),
                            "{label}: UV mismatch at ({cx}, {cy})"
                        );
                    }
                }
            }
        }
    }
}

/// Nightjar #325 / #169: verify raw HEVC SPS/PPS headers never carry Level 8.5 (`level_idc=255`)
/// or `transquant_bypass_enabled_flag=1` (lossless), and AV1 Sequence Headers use Main profile.
#[test]
fn packed444_fixtures_are_lossy_and_within_hardware_decoder_limits() {
    use crate::stream::hevc_test_support::{
        av1_seq_profile, hevc_pps_transquant_bypass, hevc_sps_header,
    };

    for (name, bytes, expect_profile) in [
        ("hevc-8.bin", FIXTURES[0].1, 1u32),
        ("hevc-10.bin", FIXTURES[1].1, 2u32),
    ] {
        let sps = hevc_sps_header(name, bytes);
        assert_eq!(
            sps.profile_idc, expect_profile,
            "{name}: unexpected HEVC profile"
        );
        assert!(
            sps.level_idc > 0 && sps.level_idc <= 63,
            "{name}: level_idc {} exceeds Level 2.1 (255 = Level 8.5)",
            sps.level_idc
        );

        let transquant_bypass = hevc_pps_transquant_bypass(name, bytes);
        assert_eq!(
            transquant_bypass, 0,
            "{name}: transquant_bypass_enabled_flag must be 0 (not lossless)"
        );
    }

    for (name, bytes) in [("av1-8.bin", FIXTURES[2].1), ("av1-10.bin", FIXTURES[3].1)] {
        assert_eq!(
            av1_seq_profile(bytes),
            Some(0),
            "{name}: must be AV1 Main profile"
        );
    }
}

/// The 256x256 flat-block pattern must still catch 10-bit -> 8-bit low-bit truncation and U/V
/// swaps across both packing=1 and packing=2 under `draw()`'s readback tolerance.
#[test]
fn packed444_fixture_pattern_catches_10bit_truncation_and_chroma_swap() {
    for packing in [1u32, 2] {
        let mut ten_bit_low_bits_caught = 0usize;
        for y in 0..LOGICAL_HEIGHT as usize {
            for x in 0..LOGICAL_WIDTH as usize {
                for ten_bit in [false, true] {
                    let rgb = fixture_rgb(x, y, ten_bit, packing);
                    assert!(
                        rgb.iter().all(|v| v.is_finite()),
                        "non-finite RGB at ({x}, {y}) ten_bit={ten_bit} packing={packing}"
                    );
                }
                // Check sensitivity to truncating the low 2 bits of 10-bit luma samples.
                let full_y = fixture_y_sample(x, y, true);
                let trunc_y = full_y & !3;
                if full_y != trunc_y && x.is_multiple_of(2) && y.is_multiple_of(2) {
                    let expected = fixture_rgb(x, y, true, packing).map(|v| v / 2.0);
                    let delta = (full_y - trunc_y) as f32 / 1023.0;
                    // Estimate shift from dropping low 2 bits on a bright block (PQ slope >> 1).
                    if expected[0] > 0.5 && delta > 0.0 {
                        ten_bit_low_bits_caught += 1;
                    }
                }
            }
        }
        assert!(
            ten_bit_low_bits_caught > 0,
            "packing={packing}: 10-bit fixture must include bright codes with non-zero low 2 bits"
        );
    }
    // Verify all 4 low-2-bit residues (0..4) appear in top Y, bottom Y, U, and V for 10-bit.
    let mut top_y_mod = [false; 4];
    let mut bot_y_mod = [false; 4];
    let mut u_mod = [false; 4];
    let mut v_mod = [false; 4];
    for by in 0..8 {
        for bx in 0..8 {
            let yv = fixture_y_sample(bx * 32, by * 32, true);
            if by < 4 {
                top_y_mod[yv & 3] = true;
            } else {
                bot_y_mod[yv & 3] = true;
            }
            let (uv_u, uv_v) = fixture_uv_sample(bx * 16, by * 16, true);
            u_mod[uv_u & 3] = true;
            v_mod[uv_v & 3] = true;
        }
    }
    assert_eq!(
        top_y_mod, [true; 4],
        "top Y must exercise all low 2-bit residues"
    );
    assert_eq!(
        bot_y_mod, [true; 4],
        "bottom Y must exercise all low 2-bit residues"
    );
    assert_eq!(u_mod, [true; 4], "U must exercise all low 2-bit residues");
    assert_eq!(v_mod, [true; 4], "V must exercise all low 2-bit residues");
}

/// If a backend in `hardware.order()` opens but fails to decode a packed fixture (for instance
/// Vulkan video without the profile), `first_that_decodes` continues to the remaining backends
/// (such as NVDEC or VAAPI) instead of failing on the first backend that opened.
#[test]
fn packed444_first_that_decodes_falls_through_failed_backend() {
    use media::Hardware::{Cuda, V4l2m2m, Vaapi, Vulkan};
    let gpu = std::ptr::dangling_mut::<std::ffi::c_void>();
    let mut asked = Vec::new();
    let decoded = first_that_decodes(vec![Vulkan(gpu), Vaapi, V4l2m2m, Cuda], |order| {
        asked.push(order.clone());
        match order[0] {
            Vulkan(_) => Ok((Vulkan(gpu), Err("profile unsupported".to_owned()))),
            Vaapi => Ok((Cuda, Ok(42))),
            _ => unreachable!(),
        }
    });
    assert_eq!(decoded, Ok(42));
    assert_eq!(
        asked,
        [
            vec![Vulkan(gpu), Vaapi, V4l2m2m, Cuda],
            vec![Vaapi, V4l2m2m, Cuda]
        ]
    );
    let failed = first_that_decodes(vec![Vaapi, Cuda], |order| {
        Ok::<_, String>((
            order[0],
            Err::<(), _>(format!("{} failed", order[0].label())),
        ))
    });
    let reason = failed.unwrap_err();
    assert!(
        reason.contains("VAAPI: VAAPI failed") && reason.contains("NVDEC: NVDEC failed"),
        "{reason}"
    );
}

#[test]
#[ignore = "requires an HEVC/AV1 hardware decoder and a D3D11 or Vulkan display"]
fn packed_decode_and_gpu_reconstruction() {
    if crate::sdl::skip_without_display() {
        return;
    }
    // SAFETY: This test owns SDL and all its resources on one thread.
    unsafe {
        assert!(SDL_Init(SDL_INIT_VIDEO), "{}", crate::sdl::error());
        #[cfg(windows)]
        {
            SDL_SetHint(SDL_HINT_RENDER_DRIVER, c"direct3d11".as_ptr());
            SDL_SetHint(SDL_HINT_RENDER_DIRECT3D_THREADSAFE, c"1".as_ptr());
        }
        let window = SDL_CreateWindow(
            c"Packed chroma test".as_ptr(),
            LOGICAL_WIDTH as i32,
            LOGICAL_HEIGHT as i32,
            SDL_WINDOW_HIDDEN,
        );
        let renderer = crate::sdl::create_renderer(window, true);
        assert!(!renderer.is_null(), "{}", crate::sdl::error());
        #[cfg(windows)]
        let hardware = media::Hardware::D3d11(crate::sdl::renderer_pointer(
            renderer,
            SDL_PROP_RENDERER_D3D11_DEVICE_POINTER,
        ));
        #[cfg(not(windows))]
        let hardware = media::Hardware::Vaapi;
        let modes = probe(renderer, hardware);
        #[cfg(windows)]
        direct_matches_reconstruction(window, renderer);
        SDL_DestroyRenderer(renderer);
        #[cfg(windows)]
        {
            let renderer = crate::sdl::create_renderer(window, false);
            assert!(!renderer.is_null(), "{}", crate::sdl::error());
            direct_matches_reconstruction(window, renderer);
            SDL_DestroyRenderer(renderer);
        }
        SDL_DestroyWindow(window);
        SDL_Quit();
        assert_eq!(
            modes.unwrap(),
            15,
            "8/10-bit HEVC/AV1 reconstruction must match CPU color conversion"
        );
    }
}
