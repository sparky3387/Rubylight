use super::*;

const SEVEN_ONE: u32 = 0x63f;
const FIVE_ONE_BACK: u32 = 0x3f;
const FIVE_ONE_SIDE: u32 = 0x60f;

fn impulse(slot: usize, frames: usize) -> Vec<f32> {
    let mut input = vec![0.; frames * 8];
    input[slot] = 1.;
    input
}

fn render(binaural: &mut Binaural, input: &[f32]) -> Vec<f32> {
    let mut output = vec![0.; input.len() / 4];
    binaural.render(input, &mut output);
    output
}

fn ear(output: &[f32], ear: usize) -> Vec<f32> {
    output.iter().skip(ear).step_by(2).copied().collect()
}

fn noise(frames: usize, seed: u64) -> Vec<f32> {
    let mut state = seed;
    (0..frames * 8)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 40) as f32 / (1u64 << 24) as f32) - 0.5
        })
        .collect()
}

#[test]
fn the_7_1_and_5_1_direction_sets() {
    let seven = Layout::new(8, SEVEN_ONE).unwrap();
    assert!(seven.surround());
    assert_eq!(
        seven.directions(),
        [
            Some(30),
            Some(-30),
            Some(0),
            None,
            Some(135),
            Some(-135),
            Some(90),
            Some(-90)
        ]
    );
    let back = Layout::new(6, FIVE_ONE_BACK).unwrap();
    assert_eq!(
        back.directions(),
        [
            Some(30),
            Some(-30),
            Some(0),
            None,
            Some(110),
            Some(-110),
            None,
            None
        ]
    );
    let side = Layout::new(6, FIVE_ONE_SIDE).unwrap();
    assert_eq!(
        side.directions(),
        [
            Some(30),
            Some(-30),
            Some(0),
            None,
            None,
            None,
            Some(110),
            Some(-110)
        ]
    );
    // No surround speakers: today's downmix stays.
    let stereo = Layout::new(2, 3).unwrap();
    assert!(!stereo.surround());
    assert_eq!(stereo.downmix[0], [1., 0., 0., 0., 0., 0., 0., 0.]);
    assert_eq!(stereo.downmix[1], [0., 1., 0., 0., 0., 0., 0., 0.]);
    assert!(!Layout::new(1, 4).unwrap().surround());
}

#[test]
fn the_downmix_of_the_8_slots_matches_2_channel_capture() {
    for (channels, mask) in [
        (8, SEVEN_ONE),
        (6, FIVE_ONE_BACK),
        (6, FIVE_ONE_SIDE),
        (2, 3),
        (1, 4),
    ] {
        let layout = Layout::new(channels, mask).unwrap();
        let stereo = crate::audio::mix_matrix(channels, mask, 2).unwrap();
        let eight = crate::audio::mix_matrix(channels, mask, 8).unwrap();
        let source: Vec<f32> = (0..channels).map(|i| 0.1 + i as f32 * 0.07).collect();
        let capture: Vec<f32> = eight
            .iter()
            .map(|row| row.iter().zip(&source).map(|(a, b)| a * b).sum())
            .collect();
        let mut output = [0.; 2];
        downmix(&layout.downmix, &capture, &mut output);
        for ear in 0..2 {
            let want: f32 = stereo[ear].iter().zip(&source).map(|(a, b)| a * b).sum();
            assert!((output[ear] - want).abs() < 1e-6, "{channels} {mask:x}");
        }
    }
}

#[test]
fn a_stereo_downmix_is_bit_exact() {
    let layout = Layout::new(2, 3).unwrap();
    let mut input = noise(480, 7);
    input[0] = -0.;
    input[9] = f32::MIN_POSITIVE / 4.;
    let mut output = vec![0.; 960];
    downmix(&layout.downmix, &input, &mut output);
    for (out, frame) in output
        .as_chunks::<2>()
        .0
        .iter()
        .zip(input.as_chunks::<8>().0)
    {
        assert_eq!(out[0].to_bits(), frame[0].to_bits());
        assert_eq!(out[1].to_bits(), frame[1].to_bits());
    }
}

#[test]
fn an_impulse_in_each_slot_comes_out_as_its_hrir() {
    let layout = Layout::new(8, SEVEN_ONE).unwrap();
    let mut binaural = Binaural::new(&layout, 1.);
    for (slot, azimuth) in layout.directions().iter().enumerate() {
        let output = render(&mut binaural, &impulse(slot, TAPS * 2));
        match azimuth {
            Some(azimuth) => {
                let pair = hrir::pair(*azimuth);
                for (e, filter) in pair.iter().enumerate() {
                    let got = ear(&output, e);
                    let want: Vec<f32> = filter
                        .iter()
                        .map(|v| if v.abs() < TAP_FLOOR { 0. } else { *v })
                        .collect();
                    assert_eq!(&got[..TAPS], &want[..], "{slot} {e}");
                    assert!(got[TAPS..].iter().all(|v| *v == 0.));
                }
            }
            None => {
                // LFE: both ears at -6 dB, unfiltered.
                assert_eq!(&output[..2], &[0.5, 0.5]);
                assert!(output[2..].iter().all(|v| *v == 0.));
            }
        }
    }
}

#[test]
fn no_scaled_tap_is_below_the_floor() {
    // The SADIE fade leaves ~1e-37 in every filter's last tap.
    assert!(
        hrir::pair(30)
            .iter()
            .any(|h| h.iter().any(|v| *v != 0. && v.abs() < TAP_FLOOR))
    );
    for (channels, mask) in [(8, SEVEN_ONE), (6, FIVE_ONE_BACK), (6, FIVE_ONE_SIDE)] {
        let layout = Layout::new(channels, mask).unwrap();
        for level in [layout.level(), 1.] {
            let binaural = Binaural::new(&layout, level);
            for speaker in &binaural.speakers {
                for v in speaker.taps.iter().flatten() {
                    assert!(*v == 0. || v.abs() >= TAP_FLOOR, "{mask:x} {v:e}");
                }
            }
        }
    }
}

#[test]
fn a_normal_level_sine_makes_no_subnormal_products_or_outputs() {
    let layout = Layout::new(8, SEVEN_ONE).unwrap();
    let mut binaural = Binaural::new(&layout, layout.level());
    let frames = 4800;
    let input: Vec<f32> = (0..frames * 8)
        .map(|i| {
            let (n, slot) = (i / 8, i % 8);
            let hz = 220. + 110. * slot as f32;
            0.05 * (std::f32::consts::TAU * hz * n as f32 / 48_000.).sin()
        })
        .collect();
    let subnormal = |v: f32| v != 0. && !v.is_normal();
    assert!(!input.iter().any(|v| subnormal(*v)));
    for chunk in input.chunks(480 * 8) {
        // Every product the FIR forms over this packet: history and packet
        // samples against every tap of both ears.
        for speaker in &binaural.speakers {
            let line: Vec<f32> = speaker
                .line
                .iter()
                .copied()
                .chain(chunk.iter().skip(speaker.slot).step_by(8).copied())
                .collect();
            for h in speaker.taps.iter().flatten() {
                assert!(!line.iter().any(|x| subnormal(h * x)), "{h:e}");
            }
        }
        let output = render(&mut binaural, chunk);
        assert!(!output.iter().any(|v| subnormal(*v)));
    }
}

#[test]
fn front_left_reaches_the_left_ear_earlier_and_louder_and_mirrors_front_right() {
    let layout = Layout::new(8, SEVEN_ONE).unwrap();
    let mut binaural = Binaural::new(&layout, 1.);
    let fl = render(&mut binaural, &impulse(0, TAPS));
    let fr = render(&mut binaural, &impulse(1, TAPS));
    let (left, right) = (ear(&fl, 0), ear(&fl, 1));
    let onset = |h: &[f32]| h.iter().position(|v| v.abs() > 0.05).unwrap();
    let energy = |h: &[f32]| h.iter().map(|v| v * v).sum::<f32>();
    assert!(onset(&left) < onset(&right));
    assert!(energy(&left) > 2. * energy(&right));
    assert_eq!(ear(&fr, 1), left);
    assert_eq!(ear(&fr, 0), right);
    let fc = render(&mut binaural, &impulse(2, TAPS));
    assert_eq!(ear(&fc, 0), ear(&fc, 1));
}

#[test]
fn rendering_matches_an_f64_reference_convolution_in_any_packet_size() {
    let layout = Layout::new(8, SEVEN_ONE).unwrap();
    let level = layout.level();
    let input = noise(4800, 1);
    let frames = input.len() / 8;
    let mut want = vec![0f64; frames * 2];
    for (slot, azimuth) in layout.directions().iter().enumerate() {
        for n in 0..frames {
            let x = |k: usize| input[(n - k) * 8 + slot] as f64;
            for e in 0..2 {
                want[n * 2 + e] += match azimuth {
                    Some(azimuth) => {
                        let h = &hrir::pair(*azimuth)[e];
                        (0..TAPS.min(n + 1))
                            .map(|k| h[k] as f64 * x(k))
                            .sum::<f64>()
                    }
                    None => 0.5 * x(0),
                } * level as f64;
            }
        }
    }
    for packet in [100, 240, 480, 960, 4800] {
        let mut binaural = Binaural::new(&layout, level);
        let mut got = Vec::new();
        for chunk in input.chunks(packet * 8) {
            got.extend(render(&mut binaural, chunk));
        }
        let error = got
            .iter()
            .zip(&want)
            .map(|(a, b)| (*a as f64 - b).abs())
            .fold(0., f64::max);
        assert!(error < 1e-5, "{packet}: {error}");
    }
}

#[test]
fn listening_keeps_the_history_so_a_switch_is_seamless() {
    let layout = Layout::new(6, FIVE_ONE_BACK).unwrap();
    let input = noise(960, 3);
    let mut always = Binaural::new(&layout, 1.);
    let whole = render(&mut always, &input);
    let mut switched = Binaural::new(&layout, 1.);
    switched.listen(&input[..480 * 8]);
    let tail = render(&mut switched, &input[480 * 8..]);
    assert_eq!(tail, whole[960..]);
}

#[test]
fn noise_through_the_hrirs_is_as_loud_as_the_downmix() {
    for (channels, mask) in [(8, SEVEN_ONE), (6, FIVE_ONE_BACK), (6, FIVE_ONE_SIDE)] {
        let layout = Layout::new(channels, mask).unwrap();
        let mut input = noise(48_000 * 2, 11);
        for frame in input.as_chunks_mut::<8>().0 {
            for (slot, v) in frame.iter_mut().enumerate() {
                if !layout.present[slot] {
                    *v = 0.;
                }
            }
        }
        let mut binaural = Binaural::new(&layout, layout.level());
        let surround = render(&mut binaural, &input);
        let mut stereo = vec![0.; surround.len()];
        downmix(&layout.downmix, &input, &mut stereo);
        let power = |s: &[f32]| s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
        let db = 10. * (power(&surround) / power(&stereo)).log10();
        assert!(db.abs() < 0.5, "{channels} {mask:x}: {db} dB");
    }
}

#[test]
fn height_channel_7_1_4_downmix_and_binaural_level_preserve_balance_and_loudness() {
    const SEVEN_ONE_FOUR: u32 = 0x2d63f;
    let layout = Layout::new(12, SEVEN_ONE_FOUR).unwrap();
    let stereo = crate::audio::mix_matrix(12, SEVEN_ONE_FOUR, 2).unwrap();
    let eight = crate::audio::mix_matrix(12, SEVEN_ONE_FOUR, 8).unwrap();
    // Bed channels (FL, FR, FC, LFE, BL, BR, SL, SR) must match 2-channel capture
    // without double-attenuating or skewing center dialogue relative to L/R.
    for bed in 0..8 {
        let mut source = vec![0.0f32; 12];
        source[bed] = 1.0;
        let capture: Vec<f32> = eight
            .iter()
            .map(|row| row.iter().zip(&source).map(|(a, b)| a * b).sum())
            .collect();
        let mut output = [0.; 2];
        downmix(&layout.downmix, &capture, &mut output);
        let want_l: f32 = stereo[0].iter().zip(&source).map(|(a, b)| a * b).sum();
        let want_r: f32 = stereo[1].iter().zip(&source).map(|(a, b)| a * b).sum();
        assert!(
            (output[0] - want_l).abs() < 0.15 && (output[1] - want_r).abs() < 0.15,
            "bed channel {bed}: got {output:?}, want [{want_l}, {want_r}]"
        );
    }
    // Center dialogue must match stereo downmix exactly (FC row has no height folded in).
    let mut center_src = vec![0.0f32; 12];
    center_src[2] = 1.0;
    let center_cap: Vec<f32> = eight
        .iter()
        .map(|row| row.iter().zip(&center_src).map(|(a, b)| a * b).sum())
        .collect();
    let mut center_out = [0.; 2];
    downmix(&layout.downmix, &center_cap, &mut center_out);
    assert!((center_out[0] - stereo[0][2]).abs() < 1e-5);
    assert!((center_out[1] - stereo[1][2]).abs() < 1e-5);
    // Uncorrelated 12-channel noise through 8ch capture: binaural loudness matches downmix.
    let frames = 48_000;
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut capture = vec![0.0f32; frames * 8];
    for frame in capture.as_chunks_mut::<8>().0 {
        let mut src = [0.0f32; 12];
        for sample in &mut src {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *sample = ((state >> 40) as f32 / (1u64 << 24) as f32) - 0.5;
        }
        for (slot, row) in eight.iter().enumerate() {
            frame[slot] = row.iter().zip(&src).map(|(a, b)| a * b).sum();
        }
    }
    let mut binaural = Binaural::new(&layout, layout.level());
    let surround = render(&mut binaural, &capture);
    let mut down = vec![0.; surround.len()];
    downmix(&layout.downmix, &capture, &mut down);
    let power = |s: &[f32]| s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
    let db = 10. * (power(&surround) / power(&down)).log10();
    assert!(db.abs() < 0.5, "7.1.4 loudness mismatch: {db} dB");
}

mod mid_side_tests {
    use super::super::*;

    #[test]
    fn mid_side_and_center_decomposition_matches_direct_convolution_within_1e_5() {
        for (channels, mask, expected_pairs, expected_centers) in
            [(8, 0x63f, 3, 1), (6, 0x3f, 2, 1), (6, 0x60f, 2, 1)]
        {
            let layout = Layout::new(channels, mask).unwrap();
            let level = layout.level();
            let mut binaural = Binaural::new(&layout, level);
            assert_eq!(binaural.pairs.len(), expected_pairs);
            assert_eq!(binaural.centers.len(), expected_centers);
            assert!(binaural.unpaired.is_empty());
            for pair in &binaural.pairs {
                for &v in pair
                    .taps_mid
                    .iter()
                    .chain(pair.taps_side.iter())
                    .chain(pair.taps_near.iter())
                    .chain(pair.taps_far.iter())
                {
                    assert!(v == 0. || v.abs() >= TAP_FLOOR, "{v:e}");
                }
            }
            for center in &binaural.centers {
                for &v in center.taps.iter() {
                    assert!(v == 0. || v.abs() >= TAP_FLOOR, "{v:e}");
                }
            }
            // Deterministic pseudo-random multi-channel input across 1200 frames.
            let frames = 1200;
            let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ u64::from(mask);
            let input: Vec<f32> = (0..frames * 8)
                .map(|_| {
                    state = state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    ((state >> 40) as f32 / (1u64 << 24) as f32) - 0.5
                })
                .collect();
            let mut direct_speakers: Vec<Speaker> = layout
                .directions()
                .iter()
                .enumerate()
                .filter_map(|(slot, az)| {
                    Some(Speaker {
                        slot,
                        taps: build_taps(hrir::pair((*az)?), level),
                        line: vec![0.; TAPS - 1],
                    })
                })
                .collect();
            let mut direct_l = vec![0f32; frames];
            let mut direct_r = vec![0f32; frames];
            if layout.present[LFE] {
                for (i, frame) in input.as_chunks::<8>().0.iter().enumerate() {
                    let v = frame[LFE] * LFE_GAIN * level;
                    direct_l[i] = v;
                    direct_r[i] = v;
                }
            }
            for sp in &mut direct_speakers {
                sp.feed(&input);
                convolve_dual(
                    &sp.line,
                    &sp.taps[0],
                    &sp.taps[1],
                    frames,
                    &mut direct_l,
                    &mut direct_r,
                );
            }
            let mut got = vec![0f32; frames * 2];
            for (in_chunk, out_chunk) in input.chunks(240 * 8).zip(got.chunks_mut(240 * 2)) {
                binaural.render(in_chunk, out_chunk);
            }
            let mut max_err = 0f32;
            for i in 0..frames {
                max_err = max_err
                    .max((got[i * 2] - direct_l[i]).abs())
                    .max((got[i * 2 + 1] - direct_r[i]).abs());
            }
            assert!(max_err < 1e-5, "{channels}ch {mask:#x}: max_err={max_err}");
        }
    }

    #[test]
    fn simd_fir_kernels_match_scalar_reference_across_frame_lengths() {
        let layout = Layout::new(8, super::SEVEN_ONE).unwrap();
        let level = layout.level();
        let pair_hrir = hrir::pair(30);
        let center_hrir = hrir::pair(0);
        let mut taps_l = [0f32; TAPS];
        let mut taps_r = [0f32; TAPS];
        let mut taps_mid = [0f32; TAPS];
        let mut taps_side = [0f32; TAPS];
        let mut taps_c = [0f32; TAPS];
        for k in 0..TAPS {
            let near = flush_tap(pair_hrir[0][TAPS - 1 - k] * level);
            let far = flush_tap(pair_hrir[1][TAPS - 1 - k] * level);
            taps_l[k] = near;
            taps_r[k] = far;
            taps_mid[k] = flush_tap(0.5 * (near + far));
            taps_side[k] = flush_tap(0.5 * (near - far));
            taps_c[k] = flush_tap(center_hrir[0][TAPS - 1 - k] * level);
        }
        let raw = super::noise(600, 0xfeed_face);
        for frames in [1usize, 7, 8, 15, 16, 23, 31, 32, 33, 100, 240, 255] {
            let line_a: Vec<f32> = (0..frames + TAPS).map(|i| raw[i * 8]).collect();
            let line_b: Vec<f32> = (0..frames + TAPS).map(|i| raw[i * 8 + 1]).collect();

            let (mut sl, mut sr) = (vec![0.1f32; frames], vec![-0.2f32; frames]);
            let (mut vl, mut vr) = (sl.clone(), sr.clone());
            convolve_mid_side_scalar(
                &line_a, &line_b, &taps_mid, &taps_side, frames, &mut sl, &mut sr,
            );
            convolve_mid_side(
                &line_a, &line_b, &taps_mid, &taps_side, frames, &mut vl, &mut vr,
            );
            for i in 0..frames {
                assert!(
                    (sl[i] - vl[i]).abs() < 1e-6,
                    "mid_side L frames={frames} i={i}"
                );
                assert!(
                    (sr[i] - vr[i]).abs() < 1e-6,
                    "mid_side R frames={frames} i={i}"
                );
            }

            let (mut sl, mut sr) = (vec![0.1f32; frames], vec![-0.2f32; frames]);
            let (mut vl, mut vr) = (sl.clone(), sr.clone());
            convolve_dual_scalar(&line_a, &taps_l, &taps_r, frames, &mut sl, &mut sr);
            convolve_dual(&line_a, &taps_l, &taps_r, frames, &mut vl, &mut vr);
            for i in 0..frames {
                assert!((sl[i] - vl[i]).abs() < 1e-6, "dual L frames={frames} i={i}");
                assert!((sr[i] - vr[i]).abs() < 1e-6, "dual R frames={frames} i={i}");
            }

            let (mut sl, mut sr) = (vec![0.1f32; frames], vec![-0.2f32; frames]);
            let (mut vl, mut vr) = (sl.clone(), sr.clone());
            convolve_mono_scalar(&line_a, &taps_c, frames, &mut sl, &mut sr);
            convolve_mono(&line_a, &taps_c, frames, &mut vl, &mut vr);
            for i in 0..frames {
                assert!((sl[i] - vl[i]).abs() < 1e-6, "mono L frames={frames} i={i}");
                assert!((sr[i] - vr[i]).abs() < 1e-6, "mono R frames={frames} i={i}");
            }
        }
    }
}
