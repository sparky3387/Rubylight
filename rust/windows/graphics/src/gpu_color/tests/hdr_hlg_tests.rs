//! HDR PQ, HLG, Dolby Vision 8.4, locking and UAV feature-level GPU color tests.

use super::*;

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn hdr_full_and_limited_range_match_absolute_pq_on_both_gpu_paths() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let compute = crate::compute::Compute::for_device(&gpu.device)?;
    // scRGB 1.0 is 80 cd/m². These PQ values independently anchor black,
    // SDR reference white, 1000-nit highlights and the 10000-nit ceiling.
    let pq = [0., 0.48585677, 0.7518271, 1.];
    let image = make_image(&[[0.; 3], [1.; 3], [12.5; 3], [125.; 3]], 64, 64);
    let source = GpuImage::upload_settled(&gpu, &image)?;
    for full in [false, true] {
        let config = butterpollo_media_policy::rtsp::Negotiated {
            width: image.width,
            height: image.height,
            codec: 2,
            hdr: true,
            csc_mode: 4 | u8::from(full),
            ..Default::default()
        };
        let mut graphics = Converter::new(&gpu, &config, (image.width, image.height, image.pixel))?;
        let graphics_pixels = readback(&gpu, graphics.convert(&source)?.as_ref())?;
        let mut converter =
            crate::compute::Converter::new(compute.clone(), image.width, image.height, true)?;
        converter.values = constants(
            &config,
            (image.width, image.height, image.pixel),
            [100., 1.],
            None,
        );
        let opened = compute.open(&source.texture)?;
        let converted =
            converter.convert(&opened, crate::compute::format(image.pixel), None, &source)?;
        converted.wait()?;
        let compute_pixels = readback_compute(&compute, &converted.texture)?;
        for (path, pixels) in [("D3D11", graphics_pixels), ("D3D12", compute_pixels)] {
            let width = image.width as usize;
            for (patch, pq) in pq.into_iter().enumerate() {
                let x = patch * 64 + 32;
                let wanted = if full { 1023. * pq } else { 64. + 876. * pq };
                let luma = pixels[32 * width + x];
                assert!(
                    (f64::from(luma) - wanted).abs() <= 2.,
                    "{path} full={full} patch={patch}: luma {luma}, wanted {wanted}"
                );
                for c in 0..2 {
                    let chroma = pixels[width * image.height as usize + 16 * width + x + c];
                    assert!(
                        chroma.abs_diff(512) <= 1,
                        "{path} full={full} patch={patch}: neutral chroma {chroma}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn hlg_streams_and_dolby_vision_8_4_tell_the_shader_hlg() {
    // cbuffer Config: hdr=5. rubylight_protocol::hdr: PQ 1, HLG 2, DV_81 4, DV_84 8.
    let hdr = |hdr, hdr_format| {
        let config = butterpollo_media_policy::rtsp::Negotiated {
            width: 64,
            height: 64,
            codec: 1,
            hdr,
            hdr_format,
            ..Default::default()
        };
        constants(&config, (64, 64, Pixel::RgbaF16), [100., 1.], None)[5]
    };
    assert_eq!(hdr(false, 0), 0);
    assert_eq!(hdr(false, 2), 0, "HLG needs an HDR stream");
    assert_eq!(hdr(true, 0), 1);
    assert_eq!(hdr(true, 1), 1);
    assert_eq!(hdr(true, 4), 1);
    assert_eq!(hdr(true, 2), 2);
    assert_eq!(hdr(true, 8), 2);
}

#[test]
fn the_shader_hlg_constants_match_arib_std_b67() {
    // ARIB STD-B67: b = 1 - 4a, c = 0.5 - a ln(4a), and the statistics' cap is
    // PQ at the 1000-nit grading (`color::tests` checks PQ itself).
    let a: f64 = 0.17883277;
    let pq_1000 = {
        let y = 0.1f64.powf(2610. / 16384.);
        ((3424. / 4096. + 2413. / 128. * y) / (1. + 2392. / 128. * y)).powf(2523. / 32.)
    };
    for (literal, value) in [
        ("0.17883277", a),
        ("0.28466892", 1. - 4. * a),
        ("0.55991073", 0.5 - a * (4. * a).ln()),
        ("0.7518271", pq_1000),
    ] {
        assert!(SHADER.contains(literal), "color.hlsl lost {literal}");
        assert!(
            (literal.parse::<f64>().unwrap() - value).abs() < 1e-7,
            "{literal} vs {value}"
        );
    }
    assert!(SHADER.contains("(1.0 - 1.2) / 1.2"), "system gamma 1.2");
    assert!(SHADER.contains("80.0 / 1000.0"), "the 1000-nit grading");
}

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views and D3D12 compute"]
fn gpu_hlg_matches_the_cpu_reference_in_every_converter() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    // Grey at 0, 80, 203, 1000 and 2000 nits, then saturated red at 1000.
    let colours = [
        [0.; 3],
        [1.; 3],
        [203. / 80.; 3],
        [12.5; 3],
        [25.; 3],
        [12.5, 0., 0.],
    ];
    let image = make_image(&colours, 64, 64);
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: image.width,
        height: image.height,
        codec: 1,
        hdr: true,
        hdr_format: 2,
        ..Default::default()
    };
    let source = (image.width, image.height, image.pixel);
    let uploaded = GpuImage::upload_settled(&gpu, &image)?;
    let mut graphics = Converter::new(&gpu, &config, source)?;
    let graphics = readback(&gpu, graphics.convert(&uploaded)?.as_ref())?;
    let queue = crate::compute::Compute::for_device(&gpu.device)?;
    let mut converter =
        crate::compute::Converter::new(queue.clone(), image.width, image.height, true)?;
    converter.values = constants(&config, source, [100., 1.], None);
    let opened = queue.open(&uploaded.texture)?;
    let converted = converter.convert(
        &opened,
        crate::compute::format(image.pixel),
        None,
        &uploaded,
    )?;
    converted.wait()?;
    let compute = readback_compute(&queue, &converted.texture)?;
    let width = image.width as usize;
    for (patch, colour) in colours.iter().enumerate() {
        // BT.2020 primaries are Rec.709's for grey; red goes through the
        // shader's gamut matrix.
        let light = if patch == 5 {
            [0.627404, 0.069097, 0.016391].map(|k| k * 12.5)
        } else {
            colour.map(f64::from)
        };
        let rgb = crate::color::hlg(light);
        let y = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
        let expected = (64. + 876. * y).round().clamp(0., 1023.);
        let x = patch * 64 + 32;
        for (path, output) in [("graphics", &graphics), ("compute", &compute)] {
            let actual = f64::from(output[32 * width + x]);
            assert!(
                (actual - expected).abs() <= 2.,
                "{path} patch {patch}: luma {actual}, wanted {expected}"
            );
        }
    }
    // HLG's peak and BT.2408's reference white, in codes.
    assert!(graphics[32 * width + 3 * 64 + 32].abs_diff(940) <= 1);
    assert!(graphics[32 * width + 2 * 64 + 32].abs_diff(721) <= 1);
    Ok(())
}

/// PyroWave's compute conversion (`pyrowave::ComputePlanes`) of an HLG stream:
/// the R16 luma plane holds code / 1023 and matches `color::hlg`.
#[test]
#[ignore = "requires D3D12 compute"]
fn pyrowave_planes_hlg_matches_the_cpu_reference() -> Result<()> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let compute = crate::compute::Compute::for_device(&gpu.device)?;
    // Grey at 0, 80, 203, 1000 and 2000 nits.
    let colours = [[0.; 3], [1.; 3], [203. / 80.; 3], [12.5; 3], [25.; 3]];
    let image = GpuImage::upload_settled(&gpu, &make_image(&colours, 64, 64))?;
    // SAFETY: `compute.device` is a live D3D12 device.
    let fence: ID3D12Fence = unsafe { compute.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let width = image.width as usize;
    for (value, yuv444) in [(1, false), (2, true)] {
        let config = butterpollo_media_policy::rtsp::Negotiated {
            width: image.width,
            height: image.height,
            codec: 3,
            hdr: true,
            // rubylight_protocol::hdr::HLG
            hdr_format: 2,
            yuv444,
            ..Default::default()
        };
        let source = (image.width, image.height, image.pixel);
        let outputs = PlanarConverter::new(&gpu, &config, source)?;
        let mut converter = crate::compute::Converter::new(
            compute.clone(),
            config.width,
            config.height,
            config.ten_bit(),
        )?;
        // As `ComputePlanes::convert`.
        converter.values = constants(&config, source, [100., 1.], None);
        converter.values[11] = u32::from(config.yuv444);
        let planes = crate::compute::Planes {
            planes: [
                compute.open(&outputs.textures[0])?,
                compute.open(&outputs.textures[1])?,
                compute.open(&outputs.textures[2])?,
            ],
            format: DXGI_FORMAT_R16_UNORM,
            fence: fence.clone(),
            after: value - 1,
            done: value,
        };
        converter.convert_planes(
            &compute.open(&image.texture)?,
            crate::compute::format(image.pixel),
            None,
            None,
            &planes,
            Some(&image),
        )?;
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        // SAFETY: `fence` is a live D3D12 fence.
        while unsafe { fence.GetCompletedValue() } < value {
            assert!(
                Instant::now() < deadline,
                "the compute conversion did not finish"
            );
            std::thread::yield_now();
        }
        let luma: Vec<u16> = plane_bytes(&gpu, &outputs.textures[0])?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (f64::from(u16::from_le_bytes(*pair)) * 1023. / 65535.).round() as u16)
            .collect();
        let code = |patch: usize| luma[32 * width + patch * 64 + 32];
        for (patch, colour) in colours.iter().enumerate() {
            let rgb = crate::color::hlg(colour.map(f64::from));
            let y = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
            let expected = (64. + 876. * y).round().clamp(0., 1023.);
            assert!(
                (f64::from(code(patch)) - expected).abs() <= 1.,
                "4:4:4 {yuv444} patch {patch}: luma {}, wanted {expected}",
                code(patch)
            );
        }
        // HLG's peak and BT.2408's reference white, in codes.
        assert!(code(3).abs_diff(940) <= 1, "4:4:4 {yuv444}: {}", code(3));
        assert!(code(2).abs_diff(721) <= 1, "4:4:4 {yuv444}: {}", code(2));
    }
    Ok(())
}

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn gpu_hdr_preserves_absolute_luminance_gamut_and_linear_resize() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let image = make_image(
        &[
            [0.; 3],
            [1.; 3],
            [12.5; 3],
            [125.; 3],
            [1., 0., 0.],
            [0., 1., 0.],
            [0., 0., 1.],
            [-0.5, 1., 0.5],
        ],
        64,
        64,
    );
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: image.width,
        height: image.height,
        codec: 1,
        hdr: true,
        ..Default::default()
    };
    let mut convert = Converter::new(&gpu, &config, (image.width, image.height, image.pixel))?;
    let uploaded = GpuImage::upload(&gpu, &image)?;
    let output = readback(&gpu, convert.convert(&uploaded)?.as_ref())?;
    let mut reference = vec![];
    crate::color::hdr_rgba(&image, &mut reference);
    let width = image.width as usize;
    for patch in 0..8 {
        let x = patch * 64 + 32;
        let offset = (32 * width + x) * 8;
        let rgb: [f32; 3] = std::array::from_fn(|c| {
            u16::from_le_bytes([reference[offset + c * 2], reference[offset + c * 2 + 1]]) as f32
                / 65535.
        });
        let y = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
        let expected = [
            (64. + 876. * y).round(),
            (512. + 896. * (rgb[2] - y) / (2. * (1. - 0.0593))).round(),
            (512. + 896. * (rgb[0] - y) / (2. * (1. - 0.2627))).round(),
        ];
        let actual = [
            output[32 * width + x],
            output[width * image.height as usize + 16 * width + x],
            output[width * image.height as usize + 16 * width + x + 1],
        ];
        for c in 0..3 {
            assert!(
                (actual[c] as f32 - expected[c]).abs() <= 2.,
                "patch {patch} channel {c}: {} vs {}",
                actual[c],
                expected[c]
            );
        }
    }
    assert_eq!(output[32 * width + 32], 64);
    assert_eq!(output[32 * width + 3 * 64 + 32], 940);
    convert.set_luminance([100., 2.]);
    let expanded = readback(&gpu, convert.convert(&uploaded)?.as_ref())?;
    let expected = (64. + 876. * 0.82742465f32).round() as u16; // ST.2084 at 2000 nits
    assert!(expanded[32 * width + 2 * 64 + 32].abs_diff(expected) <= 2);
    let sdr = Image {
        width: 64,
        height: 64,
        stride: 256,
        bytes: vec![255; 64 * 256],
        captured: Instant::now(),
        pixel: Pixel::Bgra8,
    };
    let sdr = GpuImage::upload(&gpu, &sdr)?;
    let mut sdr_convert = Converter::new(
        &gpu,
        &butterpollo_media_policy::rtsp::Negotiated {
            width: 64,
            height: 64,
            hdr: true,
            codec: 1,
            ..Default::default()
        },
        (64, 64, Pixel::Bgra8),
    )?;
    for (white, pq) in [
        (100., 0.5080784f32),
        (200., 0.5791332f32),
        (480., 0.6721828f32),
    ] {
        sdr_convert.set_luminance([white, 1.]);
        let output = readback(&gpu, sdr_convert.convert(&sdr)?.as_ref())?;
        assert!(output[32 * 64 + 32].abs_diff((64. + 876. * pq).round() as u16) <= 2);
    }
    let resized = make_image(&[[0.; 3], [25.; 3], [0.; 3], [25.; 3]], 1, 4);
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: 2,
        height: 2,
        codec: 1,
        hdr: true,
        ..Default::default()
    };
    let mut convert = Converter::new(
        &gpu,
        &config,
        (resized.width, resized.height, resized.pixel),
    )?;
    let output = readback(
        &gpu,
        convert
            .convert(&GpuImage::upload(&gpu, &resized)?)?
            .as_ref(),
    )?;
    for value in &output[..4] {
        assert!(value.abs_diff(723) <= 1, "1000-nit linear average: {value}");
    }
    // A wider source is letterboxed: an 8x2 image fills one row of 4x4.
    let wide = make_image(&[[125.; 3]], 8, 2);
    let mut convert = Converter::new(
        &gpu,
        &butterpollo_media_policy::rtsp::Negotiated {
            width: 4,
            height: 4,
            codec: 1,
            hdr: true,
            ..Default::default()
        },
        (wide.width, wide.height, wide.pixel),
    )?;
    let output = readback(
        &gpu,
        convert.convert(&GpuImage::upload(&gpu, &wide)?)?.as_ref(),
    )?;
    for (row, picture) in [(0, false), (1, true), (2, false), (3, false)] {
        for value in &output[row * 4..row * 4 + 4] {
            assert_eq!(*value > 100, picture, "row {row}: {value}");
        }
    }
    Ok(())
}
#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn converters_take_their_contexts_lock_once_and_hold_it_per_conversion() -> Result<()> {
    use windows::core::{IUnknown, Interface};
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let context = gpu.context.cast::<IUnknown>()?;
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: 64,
        height: 64,
        codec: 1,
        hdr: true,
        ..Default::default()
    };
    let image = GpuImage::upload(&gpu, &make_image(&[[1.; 3]], 64, 64))?;
    let mut convert = Converter::new(&gpu, &config, (64, 64, Pixel::RgbaF16))?;
    assert_eq!(convert.lock.cast::<IUnknown>()?.as_raw(), context.as_raw());
    let mut planar = PlanarConverter::new(&gpu, &config, (64, 64, Pixel::RgbaF16))?;
    let planar_lock = planar.lock.cast::<IUnknown>()?;
    assert_eq!(planar_lock.as_raw(), context.as_raw());
    // Every conversion enters and leaves it, and converts the same frame alike each time.
    let first = readback(&gpu, convert.convert(&image)?.as_ref())?;
    for _ in 0..3 {
        planar.convert(&image, [100., 1.])?;
        assert_eq!(readback(&gpu, convert.convert(&image)?.as_ref())?, first);
    }
    Ok(())
}
#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn gpu_pool_does_not_overwrite_frames_held_by_the_codec() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let black = make_image(&[[0.; 3]], 64, 64);
    let white = make_image(&[[125.; 3]], 64, 64);
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: 64,
        height: 64,
        codec: 1,
        hdr: true,
        ..Default::default()
    };
    let mut convert = Converter::new(&gpu, &config, (64, 64, Pixel::RgbaF16))?;
    let black = GpuImage::upload(&gpu, &black)?;
    let white = GpuImage::upload(&gpu, &white)?;
    let first = convert.convert(&black)?;
    let mut held = vec![first.clone()];
    for _ in 0..7 {
        held.push(convert.convert(&white)?);
    }
    assert!(convert.convert(&white).is_err());
    assert!(readback(&gpu, &first)?[..64 * 64].iter().all(|y| *y == 64));
    held.pop();
    let next = convert.convert(&white)?;
    assert!(readback(&gpu, &next)?[..64 * 64].iter().all(|y| *y == 940));
    Ok(())
}

#[test]
fn every_d3d11_uav_fits_feature_level_11_0() {
    // The D3D11 device runs at feature level 11_0 (capture.rs), where a compute shader has
    // u0-u7: a UAV at u8 or above fails CreateComputeShader (E_INVALIDARG), as u9 did for
    // the HLG prepass. Only D3D12's root UAVs may sit higher.
    const D3D12_ONLY: [&str; 1] = ["frameWarp"];
    let mut seen = 0;
    for line in SHADER.lines() {
        let Some(at) = line.find(": register(u") else {
            continue;
        };
        let slot: u32 = line[at + 12..]
            .trim_end_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .unwrap_or_else(|_| panic!("unreadable UAV register: {line}"));
        let name = line[..at].split_whitespace().last().unwrap();
        seen += 1;
        assert!(
            slot < 8 || D3D12_ONLY.contains(&name),
            "{name} at u{slot} is past feature level 11_0's u0-u7"
        );
    }
    assert!(seen >= 10, "found {seen} UAVs");
}

#[test]
fn sdr_white_scale_constants_follow_windows_nits() {
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: 1920,
        height: 1080,
        codec: 1,
        hdr: true,
        ..Default::default()
    };
    let c280 = constants(&config, (1920, 1080, Pixel::Bgra8), [280., 1.], None);
    let c480 = constants(&config, (1920, 1080, Pixel::Bgra8), [480., 1.], None);
    assert_eq!(c280[9], 3.5f32.to_bits());
    assert_eq!(c480[9], 6.0f32.to_bits());
}

#[test]
fn shader_preserves_cursor_order_pq_transparency_linear_resize_and_pyro_444_fast_path() {
    let pws_start = SHADER
        .find("float pointer_white_scale()")
        .expect("pointer_white_scale");
    let pws_end = SHADER[pws_start..]
        .find("float3 pointer_srgb(")
        .map(|o| pws_start + o)
        .expect("end of pointer_white_scale");
    assert!(
        SHADER[pws_start..pws_end].contains("if (hdr == 0 && sdrDesktop != 0) return 1.0;"),
        "pointer_white_scale must pin to 1.0 only for SDR streams on an SDR FP16 desktop"
    );

    let load_start = SHADER.find("float3 load_pixel(").expect("load_pixel");
    let load_end = SHADER[load_start..]
        .find("float3 load(")
        .map(|o| load_start + o)
        .expect("end of load_pixel");
    let load_body = &SHADER[load_start..load_end];
    let hdr_scale_at = load_body
        .find("if (hdr != 0 && pixel == 1) rgb *= hdrScale;")
        .expect("hdrScale in load_pixel");
    let bgra_hdr_at = load_body
        .find("if (hdr != 0 && pixel == 0)")
        .expect("BGRA8->HDR conversion in load_pixel");
    let pointer_at = load_body
        .find("p - pointerPosition")
        .expect("pointer compositing in load_pixel");
    assert!(
        hdr_scale_at < pointer_at,
        "hdrScale must scale FP16 desktop pixels before pointer compositing"
    );
    assert!(
        bgra_hdr_at < pointer_at,
        "BGRA8->HDR must linearize desktop pixels before pointer compositing"
    );
    assert!(
        load_body.contains("else if (c.a > 0.0)"),
        "transparent cursor pixels must skip PQ depq/pq round-trip"
    );
    assert!(
        !load_body.contains("gamma(saturate(rgb))"),
        "FP16->SDR gamma must run in sdr_signal after linear-light resizing"
    );

    let sdr_start = SHADER.find("float3 sdr_signal(").expect("sdr_signal");
    let sdr_end = SHADER[sdr_start..]
        .find("float3 nonlinear(")
        .map(|o| sdr_start + o)
        .expect("end of sdr_signal");
    assert!(
        SHADER[sdr_start..sdr_end].contains("gamma(saturate(rgb))"),
        "sdr_signal must apply sRGB gamma after linear-light resizing"
    );

    let pyro_start = SHADER.find("void pyroBlocks(").expect("pyroBlocks");
    let pyro_end = SHADER[pyro_start..]
        .find("void pyro_cs(")
        .map(|o| pyro_start + o)
        .expect("end of pyroBlocks");
    let pyro_body = &SHADER[pyro_start..pyro_end];
    let pad_at = pyro_body
        .find("if (padding != 0)")
        .expect("4:4:4 branch in pyroBlocks");
    let rgb_at = pyro_body.find("rgb_at(").expect("rgb_at in pyroBlocks");
    let pal_at = pyro_body
        .find("pixel_and_light(")
        .expect("pixel_and_light in pyroBlocks");
    assert!(
        pad_at < rgb_at && rgb_at < pal_at,
        "PyroWave 4:4:4 must branch to rgb_at before 4:2:0 pixel_and_light"
    );
}

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn gpu_hdr_cursor_is_not_double_scaled_and_bgra_honors_cursor_white_nits() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let pq_code = |nits: f64| -> u16 {
        let p = (nits / 10000.).powf(2610. / 16384.);
        let s = ((3424. / 4096. + 2413. / 128. * p) / (1. + 2392. / 128. * p)).powf(2523. / 32.);
        (64. + 876. * s).round() as u16
    };

    // FP16 desktop at 100 nits (scRGB 1.25) with RTX HDR luminance [200 nits, hdrScale = 2.0]:
    // desktop scales to 200 nits, cursor without override stays 200 nits (NOT 400 nits!),
    // and cursor with 300-nit override stays 300 nits (NOT 600 nits!).
    let fp16_img = make_image(&[[1.25; 3]], 64, 64);
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: 64,
        height: 64,
        codec: 1,
        hdr: true,
        ..Default::default()
    };
    let mut converter = Converter::new(&gpu, &config, (64, 64, Pixel::RgbaF16))?;
    converter.set_luminance([200., 2.]);
    for (override_nits, expected_cursor_nits) in [(None, 200.), (Some(300.), 300.)] {
        let mut uploaded = GpuImage::upload_settled(&gpu, &fp16_img)?;
        uploaded.cursor = Some(crate::cursor::Cursor::test_rgba(
            &gpu,
            [16, 16],
            override_nits,
        )?);
        let output = readback(&gpu, converter.convert(&uploaded)?.as_ref())?;
        let desktop_y = output[0];
        let cursor_y = output[16 * 64 + 16];
        assert!(
            desktop_y.abs_diff(pq_code(200.)) <= 2,
            "FP16 desktop {desktop_y} != {} (200 nits)",
            pq_code(200.)
        );
        assert!(
            cursor_y.abs_diff(pq_code(expected_cursor_nits)) <= 2,
            "FP16 cursor override={override_nits:?}: {cursor_y} != {} ({expected_cursor_nits} nits)",
            pq_code(expected_cursor_nits)
        );
    }

    // BGRA8 SDR capture streamed as HDR (`pixel == 0 && hdr != 0`) with 200-nit desktop white
    // and a 360-nit per-cursor override: desktop stays 200 nits while cursor renders at 360 nits.
    let bgra_img = Image {
        width: 64,
        height: 64,
        stride: 256,
        bytes: vec![255; 64 * 256],
        captured: Instant::now(),
        pixel: Pixel::Bgra8,
    };
    let mut bgra_converter = Converter::new(&gpu, &config, (64, 64, Pixel::Bgra8))?;
    bgra_converter.set_luminance([200., 1.]);
    let mut uploaded = GpuImage::upload_settled(&gpu, &bgra_img)?;
    uploaded.cursor = Some(crate::cursor::Cursor::test_rgba(
        &gpu,
        [16, 16],
        Some(360.),
    )?);
    let output = readback(&gpu, bgra_converter.convert(&uploaded)?.as_ref())?;
    assert!(
        output[0].abs_diff(pq_code(200.)) <= 2,
        "BGRA8->HDR desktop {} != {} (200 nits)",
        output[0],
        pq_code(200.)
    );
    assert!(
        output[16 * 64 + 16].abs_diff(pq_code(360.)) <= 2,
        "BGRA8->HDR cursor {} != {} (360 nits)",
        output[16 * 64 + 16],
        pq_code(360.)
    );

    // Transparent cursor pixels over a 10-bit PQ capture must be bit-identical to no cursor.
    let pq_pixel = 512u32 | (256 << 10) | (768 << 20) | (3 << 30);
    let pq_img = Image {
        width: 64,
        height: 64,
        stride: 256,
        bytes: pq_pixel
            .to_le_bytes()
            .into_iter()
            .cycle()
            .take(64 * 256)
            .collect(),
        captured: Instant::now(),
        pixel: Pixel::Rgba10Pq,
    };
    let mut pq_converter = Converter::new(&gpu, &config, (64, 64, Pixel::Rgba10Pq))?;
    let base = GpuImage::upload_settled(&gpu, &pq_img)?;
    let without_cursor = readback(&gpu, pq_converter.convert(&base)?.as_ref())?;
    let shape = windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_INFO {
        Type: windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
        Width: 4,
        Height: 2,
        Pitch: 1,
        ..Default::default()
    };
    // Pixel 2 of this monochrome cursor has AND=1, XOR=0 (alpha = 0, transparent).
    let mut cursor = crate::cursor::Cursor::new(&gpu, &shape, &[0b00110000, 0b01010000])?;
    cursor.position = [16, 16];
    let mut with_cursor_img = base;
    with_cursor_img.cursor = Some(cursor);
    let with_cursor = readback(&gpu, pq_converter.convert(&with_cursor_img)?.as_ref())?;
    assert_eq!(
        with_cursor[16 * 64 + 18],
        without_cursor[16 * 64 + 18],
        "transparent PQ cursor pixel must not suffer depq/pq drift"
    );
    Ok(())
}

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views and D3D12 compute"]
fn gpu_hdr10_pq_resize_interpolates_linear_light() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let compute = crate::compute::Compute::for_device(&gpu.device)?;
    let pack = |codes: [u16; 3]| -> [u8; 4] {
        let [r, g, b] = codes.map(u32::from);
        (r | (g << 10) | (b << 20) | (3 << 30)).to_le_bytes()
    };
    let black = pack(crate::color::scrgb_pq10([0.; 3]));
    let bright = pack(crate::color::scrgb_pq10([25.; 3]));
    let mut bytes = Vec::with_capacity(4 * 4 * 4);
    for _ in 0..4 {
        for x in 0..4 {
            bytes.extend_from_slice(if x % 2 == 0 { &black } else { &bright });
        }
    }
    let image = Image {
        width: 4,
        height: 4,
        stride: 16,
        bytes,
        captured: Instant::now(),
        pixel: Pixel::Rgba10Pq,
    };
    let uploaded = GpuImage::upload_settled(&gpu, &image)?;
    for (hdr_format, expected_y) in [(0u8, 723u16), (2u8, 940u16)] {
        let config = butterpollo_media_policy::rtsp::Negotiated {
            width: 2,
            height: 2,
            codec: 1,
            hdr: true,
            hdr_format,
            ..Default::default()
        };
        let mut d3d11 = Converter::new(&gpu, &config, (4, 4, Pixel::Rgba10Pq))?;
        let d3d11_out = readback(&gpu, d3d11.convert(&uploaded)?.as_ref())?;
        let mut d3d12 = crate::compute::Converter::new(compute.clone(), 2, 2, true)?;
        d3d12.values = constants(&config, (4, 4, Pixel::Rgba10Pq), [100., 1.], None);
        let opened = compute.open(&uploaded.texture)?;
        let converted = d3d12.convert(
            &opened,
            crate::compute::format(Pixel::Rgba10Pq),
            None,
            &uploaded,
        )?;
        converted.wait()?;
        let d3d12_out = readback_compute(&compute, &converted.texture)?;
        for (path, out) in [("D3D11", d3d11_out), ("D3D12", d3d12_out)] {
            for &y in &out[..4] {
                assert!(
                    y.abs_diff(expected_y) <= 2,
                    "{path} hdr_format={hdr_format}: 1000-nit linear PQ average {y} != {expected_y}"
                );
            }
        }
    }
    Ok(())
}
