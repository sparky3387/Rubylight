use super::*;
#[test]
fn opus_layouts_preserve_legacy_surround_quality_and_validate_custom_mapping() {
    for (channels, streams, coupled, bitrate) in
        [(2, 1, 1, 512000), (6, 6, 0, 1536000), (8, 8, 0, 2048000)]
    {
        let layout = OpusLayout::select(channels, true, None).unwrap();
        assert_eq!(
            (layout.streams, layout.coupled, layout.bitrate),
            (streams, coupled, bitrate)
        );
    }
    let layout = OpusLayout::select(6, false, Some("660012345")).unwrap();
    assert_eq!((layout.streams, layout.coupled), (6, 0));
    assert_eq!(layout.mapping, [0, 1, 2, 3, 4, 5]);
    for invalid in [
        "600012345",
        "606012345",
        "642012346",
        "88001234567",
        "64201💥",
    ] {
        assert_eq!(
            OpusLayout::select(6, false, Some(invalid)).unwrap(),
            OpusLayout::select(6, false, None).unwrap()
        );
    }
}
/// The decoded channel each input channel takes, by RFC 7845 section 5.1.1: coupled
/// stream `j` decodes to channels `2j` and `2j + 1`, mono stream `k` to `M + k`.
fn decoded_channels(layout: &OpusLayout) -> Vec<(usize, Option<usize>)> {
    let coupled = layout.coupled as usize;
    layout
        .mapping
        .iter()
        .map(|&index| {
            let index = usize::from(index);
            if index < 2 * coupled {
                (index / 2, Some(index % 2))
            } else {
                (index - coupled, None)
            }
        })
        .collect()
}
#[test]
fn seven_one_four_layouts_are_foundations_rfc_7845_mapping_tables() {
    for (quality, streams, coupled, bitrate) in [
        (false, 8, 4, audio_ext::BITRATE_714),
        (true, 12, 0, audio_ext::BITRATE_714_HQ),
    ] {
        let layout = OpusLayout::select(12, quality, None).unwrap();
        assert_eq!(
            (layout.channels, layout.streams, layout.coupled),
            (12, streams, coupled)
        );
        assert_eq!(layout.bitrate, bitrate as i32);
        // Family 255 (RFC 7845 5.1.1.4): N + M decoded channels, each entry below it,
        // and here every decoded channel used once, so nothing is duplicated or lost.
        let mut seen = layout.mapping.clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..12).collect::<Vec<u8>>(), "{quality}");
        // It matches what DESCRIBE offers.
        let offered = if quality {
            audio_ext::LAYOUT_714_HQ
        } else {
            audio_ext::LAYOUT_714
        };
        assert_eq!(layout.mapping, offered.mapping);
        let decoded = decoded_channels(&layout);
        if !quality {
            // Foundation Sunshine's 600 kb/s layout, which V+ clients assume without
            // parameters: FL FR, FC LFE, BL BR and SL SR share coupled streams in that
            // order, and the four heights are mono.
            for (stream, pair) in decoded[..8].chunks(2).enumerate() {
                assert_eq!(pair, [(stream, Some(0)), (stream, Some(1))], "{stream}");
            }
            for (height, decoded) in decoded.iter().enumerate().skip(8) {
                assert_eq!(*decoded, (height - 4, None), "{height}");
            }
            assert_eq!(layout.bitrate, 600_000);
        }
    }
    // surroundParams is single digits, so a custom 12-channel layout cannot be named.
    assert!(!OpusLayout::valid_custom("12750110"));
}
#[test]
fn five_one_is_rfc_7845_family_one() {
    // Family 1's 5.1 (RFC 7845 5.1.1.2): 4 streams, 2 coupled, mapping 0 4 1 2 3 5 in
    // Vorbis order L C R RL RR LFE. Moonlight orders FL FR FC LFE BL BR.
    let family_one = [0u8, 4, 1, 2, 3, 5];
    let vorbis_of_moonlight = [0, 2, 1, 5, 3, 4];
    let layout = OpusLayout::select(6, false, None).unwrap();
    assert_eq!((layout.streams, layout.coupled), (4, 2));
    let reordered: Vec<u8> = vorbis_of_moonlight
        .iter()
        .map(|&vorbis| family_one[vorbis])
        .collect();
    assert_eq!(layout.mapping, reordered);
}
#[test]
fn seven_one_four_capture_keeps_every_speaker_and_invents_no_heights() {
    let mask = audio_ext::CHANNEL_MASK_714;
    let matrix = mix_matrix(12, mask, 12).unwrap();
    // The endpoint's channels are in bit order: FL FR FC LFE BL BR SL SR TFL TFR TBL
    // TBR is also Moonlight's 7.1.4 order, so this is the identity.
    for (output, row) in matrix.iter().enumerate() {
        for (input, gain) in row.iter().enumerate() {
            assert_eq!(*gain, if input == output { 1. } else { 0. });
        }
    }
    // A 7.1 endpoint feeds the bed and leaves the heights silent.
    let matrix = mix_matrix(8, 0x63f, 12).unwrap();
    for (output, row) in matrix.iter().enumerate() {
        for (input, gain) in row.iter().enumerate() {
            assert_eq!(*gain, if input == output { 1. } else { 0. }, "{output}");
        }
    }
    assert!(matrix[8..].iter().flatten().all(|v| *v == 0.));
    // A two-channel endpoint of back heights has no back pair to fold them into
    // in a stereo client: its left and right take them.
    let matrix = mix_matrix(2, 0x8000 | 0x20000, 2).unwrap();
    assert!(matrix[0][0] > 0. && matrix[1][1] > 0.);
    assert_eq!((matrix[0][1], matrix[1][0]), (0., 0.));
    // Stereo goes to the fronts only.
    let matrix = mix_matrix(2, 3, 12).unwrap();
    assert_eq!((matrix[0][0], matrix[1][1]), (1., 1.));
    assert!(matrix[2..].iter().flatten().all(|v| *v == 0.));
    // 7.1 clients of a 7.1.4 endpoint keep their bed and hear each height
    // from the speaker below it at -3 dB, scaled so nothing clips. One
    // factor scales the whole bed, so the center and the side pair stay as
    // loud as the fronts.
    let matrix = mix_matrix(12, mask, 8).unwrap();
    let bed = 1. / (1. + 0.70710677);
    for (output, row) in matrix.iter().enumerate() {
        let below = [0, 1, 4, 5].iter().position(|&o| o == output);
        assert!((row[output] - bed).abs() < 1e-6, "{output}");
        if let Some(height) = below {
            assert!(
                (row[8 + height] - 0.70710677 * bed).abs() < 1e-6,
                "{output}"
            );
        }
        assert!(row.iter().sum::<f32>() <= 1. + 1e-6);
        assert_eq!(
            row.iter().filter(|v| **v != 0.).count(),
            1 + below.map_or(0, |_| 1)
        );
    }
    // 5.1 and stereo clients keep the heights too, front ones in front.
    let matrix = mix_matrix(12, mask, 6).unwrap();
    assert!(matrix[0][8] > 0. && matrix[1][9] > 0. && matrix[4][10] > 0. && matrix[5][11] > 0.);
    let level = |row: &[f32]| row.iter().sum::<f32>();
    for row in &matrix {
        assert!(level(row) <= 1. + 1e-6);
    }
    // The fronts and the center keep their relative level.
    assert!((matrix[0][0] - matrix[2][2]).abs() < 1e-6);
    assert!((level(&matrix[0]) - level(&matrix[4])).abs() < 1e-6);
    let matrix = mix_matrix(12, mask, 2).unwrap();
    assert!(matrix[0][8] > 0. && matrix[0][10] > 0. && matrix[0][9] == 0.);
    assert!(matrix[1][9] > 0. && matrix[1][11] > 0. && matrix[1][8] == 0.);
    for row in &matrix {
        assert!(row.iter().sum::<f32>() <= 1. + 1e-6);
    }
    assert!(Resampler::new(48000, 12).is_ok());
    assert!(Resampler::new(48000, 10).is_err());
}
#[test]
fn a_matrix_that_only_copies_each_channel_says_so() {
    // The common captures: stereo to stereo, surround to surround, and a
    // 7.1.4 endpoint already in Moonlight's order.
    assert!(mix_is_identity(&mix_matrix(2, 3, 2).unwrap()));
    assert!(mix_is_identity(&mix_matrix(6, 0x3f, 6).unwrap()));
    assert!(mix_is_identity(
        &mix_matrix(12, audio_ext::CHANNEL_MASK_714, 12).unwrap()
    ));
    // Everything that moves, folds or invents a channel still mixes.
    assert!(!mix_is_identity(&mix_matrix(1, 0, 2).unwrap()));
    assert!(!mix_is_identity(&mix_matrix(2, 3, 6).unwrap()));
    assert!(!mix_is_identity(&mix_matrix(8, 0x63f, 12).unwrap()));
    // A channel swap or a scaled copy is not the identity either.
    assert!(!mix_is_identity(&[vec![0., 1.], vec![1., 0.]]));
    assert!(!mix_is_identity(&[vec![0.5, 0.], vec![0., 0.5]]));
    assert!(mix_is_identity(&[vec![1., 0.], vec![0., 1.]]));
}
#[test]
fn a_48_khz_resampler_at_phase_zero_returns_the_queued_prefix() {
    let mut r = Resampler::new(48000, 2).unwrap();
    for i in 0..100 {
        r.push(&[i as f32 / 100., -(i as f32) / 100.]);
    }
    assert_eq!(r.read(0), Some(Vec::new()));
    assert_eq!(r.read(101), None);
    let out = r.read(10).unwrap();
    assert_eq!(out.len(), 20);
    for (i, frame) in out.chunks(2).enumerate() {
        assert_eq!(frame, [i as f32 / 100., -(i as f32) / 100.]);
    }
    // The read consumed exactly its prefix; the next one starts at frame 10.
    assert_eq!(r.queue.len(), 90 * 2);
    let out = r.read(90).unwrap();
    assert_eq!(out[0], 0.1);
    assert_eq!(out[out.len() - 2], 0.99);
    assert_eq!(r.read(1), None);
}
#[test]
fn fractional_rates_do_not_overrun_and_remain_bounded() {
    for rate in [8000, 44100, 48000, 96000, 192000] {
        let mut r = Resampler::new(rate, 2).unwrap();
        for i in 0..10000 {
            r.push(&[0.25, -0.25]);
            if i % 7 == 0
                && let Some(b) = r.read(240)
            {
                assert!(b.chunks(2).all(|f| f == [0.25, -0.25]));
            }
        }
        assert!(r.queue.len() <= rate as usize / 10 * 2);
    }
}
#[test]
fn a_backlog_after_a_late_tick_is_dropped_back_to_two_packets() {
    let mut r = Resampler::new(48000, 2).unwrap();
    for i in 0..48 * 50 {
        r.push(&[i as f32 / 1e6, 0.]);
    }
    // 50 ms queued: within a 60 ms limit nothing is dropped.
    assert_eq!(r.bound(60, 10), 0);
    // 50 ms down to 10 ms drops 40 ms.
    assert_eq!(r.bound(30, 10), 48 * 40);
    assert_eq!(r.queue.len() / 2, 480);
    // The newest audio is kept.
    let last = r.read(480).unwrap();
    assert_eq!(last[last.len() - 2], (48 * 50 - 1) as f32 / 1e6);
}
#[test]
fn the_hundred_millisecond_cap_reports_the_frames_it_drops() {
    for rate in [44100u32, 48000] {
        let mut r = Resampler::new(rate, 2).unwrap();
        let cap = rate as usize / 10;
        let dropped: usize = (0..cap + 300).map(|_| r.push(&[0.1, 0.1])).sum();
        assert_eq!(dropped, 300, "{rate} Hz");
        assert_eq!(r.queue.len() / 2, cap);
    }
}
#[test]
fn the_cap_fades_in_at_the_trim_boundary_like_bound() {
    let mut r = Resampler::new(48000, 2).unwrap();
    let cap = 4800usize;
    // Push 600 frames of -1.0 (which the cap trims) followed by cap frames of +1.0.
    let mut batch = vec![-1.0f32; 600 * 2];
    batch.extend(std::iter::repeat_n(1.0f32, cap * 2));
    assert_eq!(r.push_slice_clamped(&batch), 600);
    let out = r.read(200).unwrap();
    // The cap dropped 600 frames and crossfaded from the last discarded frame (-1.0) to +1.0 over 2 ms.
    assert_eq!(out[0], -1.0);
    assert!(
        out[2] > -1.0 && out[2] < 1.0,
        "second frame crossfaded smoothly: {}",
        out[2]
    );
    assert_eq!(
        out[2 * 96],
        1.0,
        "past the 2 ms crossfade the level is whole"
    );
    assert!(out[2..2 * 96].iter().all(|&v| (-1.0..=1.0).contains(&v)));
}
#[test]
fn host_audio_loss_counts_only_skips_a_late_read_explains() {
    let ms = Duration::from_millis;
    let buffer = ms(22);
    let start = Instant::now();
    let none = Duration::ZERO;
    let mut loss = HostLoss::default();
    // A skip with no late read before it is the endpoint going quiet and
    // starting again.
    assert!(!loss.read(ms(10), Some(ms(10)), buffer));
    assert!(!loss.read(ms(5), Some(ms(480)), buffer));
    // The idle host's case: reads up to 27 ms apart, but Windows skipped
    // nothing because both 10 ms packets still fit, or nothing played.
    for waited in [10, 23, 26, 27] {
        assert!(!loss.read(ms(waited), Some(none), buffer));
        for _ in 0..5 {
            assert!(!loss.read(ms(5), None, buffer));
        }
    }
    assert_eq!(loss.report(start), None);
    // The host's 40 ms stall: the late read finds the packets that fit,
    // and the skip arrives a read or two later.
    assert!(!loss.read(ms(43), Some(none), buffer));
    assert!(!loss.read(ms(5), None, buffer));
    assert!(loss.read(ms(1), Some(ms(18)), buffer));
    // Counted once.
    assert!(!loss.read(ms(5), Some(ms(10)), buffer));
    // A skip on the late read itself counts too, unless it is longer
    // than the wait.
    assert!(loss.read(ms(52), Some(ms(30)), buffer));
    assert!(!loss.read(ms(30), Some(ms(480)), buffer));
    loss.unsent();
    assert_eq!(
        loss.report(start),
        Some(HostLossReport {
            late_reads: 2,
            lost: ms(48),
            longest: ms(52),
            buffer,
            unsent: 1,
            route_unavailable: 0,
        })
    );
    // A late read explains skips for one buffer after it, not later.
    assert!(!loss.read(ms(40), Some(none), buffer));
    assert!(!loss.read(ms(10), Some(none), buffer));
    assert!(!loss.read(ms(10), None, buffer));
    assert!(!loss.read(ms(5), Some(ms(10)), buffer));
    // Further loss waits five seconds and then reports only what is new.
    loss.unsent();
    assert_eq!(loss.report(start + ms(4999)), None);
    loss.unsent();
    assert_eq!(
        loss.report(start + ms(5000)),
        Some(HostLossReport {
            late_reads: 0,
            lost: Duration::ZERO,
            longest: Duration::ZERO,
            buffer: Duration::ZERO,
            unsent: 2,
            route_unavailable: 0,
        })
    );
    assert_eq!(loss.report(start + ms(20000)), None);
    loss.route_unavailable();
    assert_eq!(
        loss.report(start + ms(20000)),
        Some(HostLossReport {
            late_reads: 0,
            lost: Duration::ZERO,
            longest: Duration::ZERO,
            buffer: Duration::ZERO,
            unsent: 0,
            route_unavailable: 1,
        })
    );
}
#[test]
fn host_audio_loss_blames_the_cause_it_saw() {
    let ms = Duration::from_millis;
    let late = HostLossReport {
        late_reads: 1,
        lost: ms(10),
        longest: ms(32),
        buffer: ms(22),
        unsent: 0,
        route_unavailable: 0,
    };
    let text = late.message();
    assert!(text.contains("Windows dropped 10 ms of captured sound because the audio sender read late 1 time (longest wait 32.0 ms; Windows keeps 22.0 ms)"), "{text}");
    assert!(text.contains("not by video bitrate"), "{text}");
    assert!(!text.contains("lower the video bitrate"), "{text}");
    let unsent = HostLossReport {
        late_reads: 0,
        lost: Duration::ZERO,
        longest: Duration::ZERO,
        buffer: Duration::ZERO,
        unsent: 3,
        route_unavailable: 0,
    };
    let text = unsent.message();
    assert!(
        text.contains("the network adapter refused 3 audio packets"),
        "{text}"
    );
    assert!(text.contains("lower the video bitrate"), "{text}");
    assert!(!text.contains("late"), "{text}");
    let route_down = HostLossReport {
        late_reads: 0,
        lost: Duration::ZERO,
        longest: Duration::ZERO,
        buffer: Duration::ZERO,
        unsent: 0,
        route_unavailable: 4,
    };
    let text = route_down.message();
    assert!(
        text.contains("the network route to the client was unavailable for 4 audio packets"),
        "{text}"
    );
    assert!(!text.contains("lower the video bitrate"), "{text}");
    assert!(!text.contains("send queue was full"), "{text}");
}

#[test]
fn host_audio_loss_ignores_startup_priming_and_normal_period_jitter() {
    let ms = Duration::from_millis;
    let buffer = ms(22);
    let start = Instant::now();

    // 1. Startup priming jump (8 ms) right after capture opens, even with an
    // 18-24 ms first wake on a 22 ms buffer, must not trigger a false warning.
    let mut loss = HostLoss::default();
    assert!(!loss.read(ms(18), Some(ms(8)), buffer));
    assert!(!loss.read(ms(24), Some(Duration::ZERO), buffer));
    assert!(!loss.read(ms(10), Some(ms(8)), buffer));
    assert_eq!(loss.report(start), None);

    // 2. After warmup, normal 10 ms period wakes with minor OS timer jitter
    // (12-16 ms <= 3/4 of a 22 ms buffer = 16.5 ms) must not be treated as late.
    for _ in 0..30 {
        assert!(!loss.read(ms(10), Some(Duration::ZERO), buffer));
    }
    for waited in [11, 12, 14, 16] {
        assert!(
            !loss.read(ms(waited), Some(ms(8)), buffer),
            "waited {waited} ms"
        );
    }
    // Same check for a 20 ms buffer (3/4 = 15 ms): 11-15 ms is not late.
    for waited in [11, 13, 15] {
        assert!(
            !loss.read(ms(waited), Some(ms(8)), ms(20)),
            "waited {waited} ms"
        );
    }
    assert_eq!(loss.report(start), None);

    // 3. Unknown buffer (0 ms) never estimates false loss.
    assert!(!loss.read(ms(50), Some(ms(20)), Duration::ZERO));
    assert_eq!(loss.report(start), None);

    // 4. Real mid-stream stall past 3/4 buffer (e.g. 25 ms wait skipping 10 ms)
    // IS counted and reported, and stays active immediately after report().
    assert!(loss.read(ms(25), Some(ms(10)), buffer));
    let report = loss.report(start).expect("mid-stream loss must report");
    assert_eq!(report.late_reads, 1);
    assert_eq!(report.lost, ms(10));
    assert_eq!(report.longest, ms(25));

    // Reporting must preserve warmup `elapsed` so another real stall right after
    // is still counted (and reported once the 5 s cooldown expires).
    assert!(loss.read(ms(25), Some(ms(10)), buffer));
    assert_eq!(loss.report(start + ms(5000)).unwrap().late_reads, 1);
}
#[test]
fn surround_upmix_does_not_duplicate_right_channel() {
    let m = mix_matrix(2, 3, 8).unwrap();
    assert_eq!(m[0], [1., 0.]);
    assert_eq!(m[1], [0., 1.]);
    assert!(m[2..].iter().flatten().all(|v| *v == 0.));
    let m = mix_matrix(6, 0x60f, 6).unwrap();
    assert_eq!(m[4][4], 1.);
    assert_eq!(m[5][5], 1.);
    assert!(
        mix_matrix(6, 0x3f, 2)
            .unwrap()
            .iter()
            .all(|r| r.iter().sum::<f32>() <= 1.00001)
    );
}
#[test]
fn seven_point_one_downmix_preserves_every_channel_for_a_five_point_one_client() {
    let matrix = mix_matrix(8, 0x63f, 6).unwrap();
    // Isolate each input speaker, as a speaker-test tone would. Fronts,
    // center and LFE stay discrete; each back/side pair shares one
    // surround output, without crossing left and right.
    for (source, destination) in [0, 1, 2, 3, 4, 5, 4, 5].into_iter().enumerate() {
        let gain = if source < 4 { 1. } else { 0.5 };
        for (output, row) in matrix.iter().enumerate() {
            assert_eq!(row[source], if output == destination { gain } else { 0. });
        }
    }
    // Correlated full-scale surround channels retain headroom.
    assert!(matrix.iter().all(|row| row.iter().sum::<f32>() == 1.));
    // Native 5.1 endpoints keep unity gain with either speaker mask.
    for mask in [0x3f, 0x60f] {
        let matrix = mix_matrix(6, mask, 6).unwrap();
        for (channel, row) in matrix.iter().enumerate() {
            assert_eq!(row[channel], 1.);
            assert_eq!(row.iter().sum::<f32>(), 1.);
        }
    }
}

#[test]
fn endpoint_front_of_center_and_back_center_fold_into_mix() {
    // FL, FR, FC, LFE, BL, BR, FLC, FRC, BC
    let mask = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x100;
    for outputs in [2, 6, 8, 12] {
        let matrix = mix_matrix(9, mask, outputs).unwrap();
        // FLC/FRC (indices 6, 7) and BC (index 8) are non-zero in every mix.
        assert!(matrix.iter().any(|row| row[6] > 0.), "{outputs}");
        assert!(matrix.iter().any(|row| row[7] > 0.), "{outputs}");
        assert!(matrix.iter().any(|row| row[8] > 0.), "{outputs}");
        for row in &matrix {
            assert!(row.iter().sum::<f32>() <= 1. + 1e-6, "{outputs}");
        }
    }
    let surround = mix_matrix(9, mask, 6).unwrap();
    assert!(surround[0][6] > 0. && surround[2][6] > 0.);
    assert!(surround[1][7] > 0. && surround[2][7] > 0.);
    assert!(surround[4][8] > 0. && surround[5][8] > 0.);
}

#[test]
fn ninety_six_khz_polyphase_resampler_attenuates_ultrasonic_aliasing() {
    let measure = |freq_hz: f64| -> f32 {
        let mut r = Resampler::new(96_000, 2).unwrap();
        for i in 0..4800 {
            let v = (2.0 * std::f64::consts::PI * freq_hz * i as f64 / 96_000.0).sin() as f32;
            r.push(&[v, v]);
        }
        let out = r.read(2000).unwrap();
        out.chunks(2)
            .skip(100)
            .map(|f| f[0].abs())
            .fold(0.0f32, f32::max)
    };
    let passband = measure(1_000.0);
    let ultrasonic = measure(40_000.0);
    assert!(passband > 0.9, "1 kHz attenuated too much: {passband}");
    assert!(
        ultrasonic < 0.05,
        "40 kHz at 96 kHz should not alias into passband: {ultrasonic}"
    );
}

#[test]
fn resampler_inplace_tail_matches_reference_and_never_reallocates() {
    // Exercise whole < POLYPHASE_CENTER_TAP (e.g. 1-2 frames at 44.1 kHz / 8 kHz),
    // whole == POLYPHASE_CENTER_TAP, and whole > POLYPHASE_CENTER_TAP (96 kHz),
    // including VecDeque wraparound across many small reads.
    for (rate, channels, read_frames) in [
        (44_100, 2, 1),
        (44_100, 2, 2),
        (44_100, 6, 3),
        (8_000, 2, 4),
        (96_000, 2, 5),
        (96_000, 8, 240),
    ] {
        let mut chunked = Resampler::new(rate, channels).unwrap();
        let mut bulk = Resampler::new(rate, channels).unwrap();
        let tail_ptr = chunked.tail.as_ptr();
        let tail_cap = chunked.tail.capacity();
        assert_eq!(tail_cap, POLYPHASE_CENTER_TAP * channels);

        let total_in = (rate as usize / 20).max(400);
        let mut input = Vec::with_capacity(total_in * channels);
        for f in 0..total_in {
            for ch in 0..channels {
                let s = ((f * 13 + ch * 7) as f32 * 0.031).sin() * 0.8;
                input.push(s);
            }
        }
        bulk.push_slice_clamped(&input);

        let mut chunked_out = Vec::new();
        let mut scratch = Vec::new();
        // Feed in uneven slices so `queue` wraps around its internal ring buffer.
        let step_frames = 17;
        for slice in input.chunks(step_frames * channels) {
            chunked.push_slice_clamped(slice);
            while chunked.read_into(read_frames, &mut scratch) {
                chunked_out.extend_from_slice(&scratch);
                assert_eq!(
                    chunked.tail.as_ptr(),
                    tail_ptr,
                    "tail buffer reallocated for {rate} Hz {channels} ch"
                );
                assert_eq!(chunked.tail.capacity(), tail_cap);
            }
        }
        let expected_frames = chunked_out.len() / channels;
        assert!(expected_frames > 16, "{rate} Hz {channels} ch");
        let bulk_out = bulk.read(expected_frames).unwrap();
        assert_eq!(chunked_out.len(), bulk_out.len());
        // After the initial pre-roll taps (first `POLYPHASE_CENTER_TAP` input frames,
        // where missing negative taps fall back to `self.queue[ch]`), chunked and bulk
        // resampling must match identically, proving the in-place `tail` ring preserves
        // every tap across all `whole` counts and `VecDeque` wraps.
        let skip_frames =
            ((POLYPHASE_CENTER_TAP as f64) * 48_000.0 / f64::from(rate)).ceil() as usize + 1;
        let skip = skip_frames * channels;
        assert!(
            chunked_out.len() > skip + 8 * channels,
            "{rate} Hz {channels} ch"
        );
        for (idx, (a, b)) in chunked_out[skip..]
            .iter()
            .zip(&bulk_out[skip..])
            .enumerate()
        {
            assert!(
                (a - b).abs() <= 1e-6,
                "{rate} Hz {channels} ch sample {}: chunked={a} bulk={b}",
                idx + skip
            );
        }
    }
}

#[test]
fn resampler_supports_hires_96_and_176_4_khz_output_rates() {
    // 96 -> 96 kHz native passthrough takes the exact bulk-copy fast path.
    let mut passthrough = Resampler::with_output_rate(96_000, 96_000, 2).unwrap();
    for i in 0..200 {
        let v = (i as f32) / 200.0;
        passthrough.push(&[v, -v]);
    }
    let out = passthrough.read(200).unwrap();
    assert_eq!(out.len(), 400);
    assert_eq!(out[20], 10.0 / 200.0);
    assert_eq!(out[21], -10.0 / 200.0);

    // 48 -> 96 kHz and 48 -> 176.4 kHz upsampling preserve a 1 kHz passband tone.
    for target in [96_000u32, 176_400u32] {
        let mut r = Resampler::with_output_rate(48_000, target, 2).unwrap();
        for i in 0..2400 {
            let v = (2.0 * std::f64::consts::PI * 1_000.0 * i as f64 / 48_000.0).sin() as f32;
            r.push(&[v, v]);
        }
        let out_frames = (target as usize / 25).min(4000);
        let out = r.read(out_frames).unwrap();
        let peak = out
            .chunks(2)
            .skip(100)
            .map(|f| f[0].abs())
            .fold(0.0f32, f32::max);
        assert!(peak > 0.9, "48 -> {target} Hz 1 kHz peak too low: {peak}");
    }

    // 192 -> 96 kHz downsampling preserves 1 kHz and attenuates 80 kHz above Nyquist.
    let measure = |freq_hz: f64| -> f32 {
        let mut r = Resampler::with_output_rate(192_000, 96_000, 2).unwrap();
        for i in 0..9600 {
            let v = (2.0 * std::f64::consts::PI * freq_hz * i as f64 / 192_000.0).sin() as f32;
            r.push(&[v, v]);
        }
        let out = r.read(4000).unwrap();
        out.chunks(2)
            .skip(200)
            .map(|f| f[0].abs())
            .fold(0.0f32, f32::max)
    };
    assert!(measure(1_000.0) > 0.9);
    assert!(measure(80_000.0) < 0.05);
}

#[test]
fn surround_71_normal_couples_back_and_side_pairs_and_matches_stock_moonlight_rotation() {
    let layout_51 = OpusLayout::select(6, false, None).unwrap();
    let layout_71 = OpusLayout::select(8, false, None).unwrap();
    let layout_71_hq = OpusLayout::select(8, true, None).unwrap();

    // 7.1 normal must couple (FL, FR)=(0,1), (BL, BR)=(2,3), (SL, SR)=(4,5) and keep C=6, LFE=7 mono.
    assert_eq!((layout_71.streams, layout_71.coupled), (5, 3));
    assert_eq!(layout_71.mapping, vec![0, 1, 6, 7, 2, 3, 4, 5]);
    assert_eq!((layout_71_hq.streams, layout_71_hq.coupled), (8, 0));
    assert_eq!(layout_71_hq.mapping, vec![0, 1, 6, 7, 2, 3, 4, 5]);

    // Simulate stock moonlight-common-c's normal-quality surround-params rotation
    // (RtspConnection.c:786-799: shifts mapping[3..n-1] right by 1 and puts mapping[n-1] at [3]).
    let rotate_moonlight = |wire: &str| -> (i32, i32, Vec<u8>) {
        let b = wire.as_bytes();
        let channels = usize::from(b[0] - b'0');
        let streams = i32::from(b[1] - b'0');
        let coupled = i32::from(b[2] - b'0');
        let mut mapping: Vec<u8> = b[3..3 + channels].iter().map(|v| v - b'0').collect();
        let lfe = mapping[channels - 1];
        mapping.copy_within(3..channels - 1, 4);
        mapping[3] = lfe;
        (streams, coupled, mapping)
    };

    // Stock DESCRIBE emits 6 surround-params lines:
    // [0] 2.0 normal, [1] 5.1 normal, [2] 7.1 normal, [3] 2.0 HQ, [4] 5.1 HQ, [5] 7.1 HQ.
    let sdp = crate::rtsp::describe(3, 7, 1, true, true, false, false, false);
    let params: Vec<&str> = sdp
        .lines()
        .filter_map(|l| l.strip_prefix("a=fmtp:97 surround-params="))
        .collect();
    assert_eq!(params.len(), 6);
    assert_eq!(
        rotate_moonlight(params[1]),
        (layout_51.streams, layout_51.coupled, layout_51.mapping)
    );
    assert_eq!(
        rotate_moonlight(params[2]),
        (layout_71.streams, layout_71.coupled, layout_71.mapping)
    );
    assert_eq!(params[5], "88001672345");

    // Custom surroundParams: gfe_wire_surround_params is the exact inverse of Moonlight's rotation.
    for custom in ["642014523", "85301672345", "85301456723"] {
        let wire = OpusLayout::gfe_wire_surround_params(custom);
        let (s, c, m) = rotate_moonlight(&wire);
        let expected = OpusLayout::select(m.len(), false, Some(custom)).unwrap();
        assert_eq!(
            (s, c, m),
            (expected.streams, expected.coupled, expected.mapping)
        );
    }
}

#[test]
fn resampler_bound_applies_two_ms_linear_fade_in_at_trim_boundary() {
    let mut r = Resampler::new(48_000, 2).unwrap();
    // Push 40 ms of -1.0 (discarded by bound) followed by 20 ms of +1.0 (kept).
    for _ in 0..48 * 40 {
        r.push(&[-1.0, -1.0]);
    }
    for _ in 0..48 * 20 {
        r.push(&[1.0, 1.0]);
    }
    let dropped = r.bound(40, 20);
    assert_eq!(dropped, 48 * 40);
    let out = r.read(48 * 20).unwrap();
    let fade = 48_000 / 500; // 96 frames (2 ms)
    assert_eq!(out[0], -1.0);
    assert_eq!(out[1], -1.0);
    assert!(out[(fade / 2) * 2].abs() < 0.04);
    assert_eq!(out[fade * 2], 1.0);
    assert_eq!(out[fade * 2 + 1], 1.0);
}
