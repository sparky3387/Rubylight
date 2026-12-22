use super::*;
fn frame(records: &[(u32, usize)]) -> Vec<u8> {
    let mut out = vec![];
    out.extend_from_slice(&(0x80000000u32 | 1919 | (1079 << 14)).to_le_bytes());
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    for &(index, size) in records {
        out.extend_from_slice(&((size as u32 / 4) << 16).to_le_bytes());
        out.extend_from_slice(&(index << 8).to_le_bytes());
        out.resize(out.len() + size - 8, 42);
    }
    out
}
#[test]
fn minimum_parity_rounding_keeps_every_planned_block_representable() {
    for total in [230, 231, 460, 462, 600, 800] {
        for critical in [1, 2, 201] {
            for minimum in [24, 42] {
                for extra in [0, 50, 200] {
                    let blocks = plan(total, critical, 20, minimum, 50, extra).unwrap();
                    assert_eq!(blocks.iter().map(|b| b.data).sum::<usize>(), total);
                    assert!(blocks.len() <= 4);
                    for block in blocks {
                        let (parity, percentage) =
                            fec_parameters(block.data, block.percentage, minimum);
                        assert_eq!(parity, (block.data * percentage).div_ceil(100));
                        assert!(block.data <= 1023);
                        assert!(percentage == 0 || block.data + parity <= 255);
                    }
                }
            }
        }
    }
}
#[test]
fn quality_bitrates_scale_with_pixels_and_frame_rate() {
    assert_eq!(minimum_kbps(1280, 720, 60_000), 138_240);
    assert_eq!(minimum_kbps(1920, 1080, 60_000), 186_624);
    assert_eq!(minimum_kbps(3840, 2160, 60_000), 746_496);
    assert_eq!(recommended_kbps(1280, 720, 60_000), 276_480);
    assert_eq!(recommended_kbps(1920, 1080, 60_000), 398_132);
    assert_eq!(recommended_kbps(3840, 2160, 60_000), 1_592_525);
    assert_eq!(minimum_kbps(1920, 1080, 30_000), 93_312);
    assert_eq!(minimum_kbps(1280, 720, 120_000), 276_480);
    assert_eq!(recommended_kbps(1280, 720, 30_000), 138_240);
    assert_eq!(recommended_kbps(1920, 1080, 120_000), 796_263);
    assert_eq!(minimum_kbps(3840, 2160, 59_940), 745_750);
    assert_eq!(recommended_kbps(3840, 2160, 59_940), 1_590_933);
}
#[test]
fn quality_bitrates_round_up_and_saturate() {
    for calculate in [minimum_kbps, recommended_kbps] {
        assert_eq!(calculate(1, 1, 1), 1);
        assert_eq!(calculate(1920, 1080, 0), 0);
        assert_eq!(calculate(0, 720, 60_000), 0);
        assert_eq!(calculate(1920, 0, 60_000), 0);
        assert_eq!(calculate(u32::MAX, u32::MAX, u32::MAX), u32::MAX);
    }
}
#[test]
fn record_hash_ignores_only_the_sequence_bits() {
    let record: Vec<u8> = (0..37u8).collect();
    let base = record_hash(&record);
    let mut sequence = record.clone();
    sequence[3] ^= 0x70;
    assert_eq!(record_hash(&sequence), base);
    for at in [0, 3, 7, 8, 20, 36] {
        let mut changed = record.clone();
        changed[at] ^= if at == 3 { 0x01 } else { 0x80 };
        assert_ne!(record_hash(&changed), base, "byte {at}");
    }
    assert_ne!(record_hash(&record[..36]), base);
    let short = [1u8, 2, 3, 4, 5];
    let mut short_sequence = short;
    short_sequence[3] ^= 0x70;
    assert_eq!(record_hash(&short_sequence), record_hash(&short));
}
#[test]
fn compatibility_matches_clients_and_checks_slices() {
    assert_eq!(
        container(&[10, 11, 12, 13], &[(1, 2), (0, 1)]).unwrap(),
        [2, 0, 0, 0, 2, 0, 0, 0, 11, 12, 1, 0, 0, 0, 10]
    );
    assert!(container(&[1], &[(usize::MAX, 1)]).is_err());
    let cap = max_frame_bytes(1392, false);
    let raw = budget(2_000_000, Duration::from_secs(1), 1392, false, 0);
    assert!(4 + raw + (raw / 8) * 4 <= cap);
    // 833333 wire bytes at 800 Mbps and 120 fps hold 546 packets; one
    // critical block of 212 takes 43 parity.
    assert_eq!(
        budget(800000, Duration::from_secs_f64(1. / 120.), 1392, true, 20),
        692120
    );
}
#[test]
fn legacy_parity_fits_the_existing_length_framing_wire_allowance() {
    let period = Duration::from_secs_f64(1. / 60.);
    for size in [256, 1392] {
        let slice = size - 16;
        for kbps in [2000, 10_000, 80_000, 300_000, 2_000_000] {
            let original = budget(kbps, period, size, false, 0);
            let packets = (12 + original + original / 8 * 4).div_ceil(slice);
            for rate in [20, 100, 255] {
                for minimum in [2, 24, 255] {
                    let image = budget_with_minimum(kbps, period, size, false, rate, minimum);
                    assert!(image <= original);
                    if image == 0 {
                        continue;
                    }
                    let data = (12 + image + image / 8 * 4).div_ceil(slice);
                    let (blocks, fitted) =
                        crate::packet::conventional_fec(data, rate as usize, minimum);
                    let aligned = data.div_ceil(blocks);
                    let actual = data
                        + (0..blocks)
                            .map(|block| {
                                parity(
                                    data.saturating_sub(block * aligned).min(aligned),
                                    fitted,
                                    minimum,
                                )
                            })
                            .sum::<usize>();
                    assert!(
                        actual <= packets,
                        "{size}/{kbps}/{rate}/{minimum}: {actual}>{packets}"
                    );
                }
            }
        }
    }
}
#[test]
fn feasible_critical_parity_reservation_matches_wire_roundtrip() {
    let packet_size = 1392;
    let shard = packet_size - 16;
    for rate in [0u32, 1, 20, 100, 101, 255] {
        for minimum in [2usize, 10, 254, 255] {
            let mut worst_parity = 0usize;
            for data in 1..=300usize {
                let bound = critical_parity_bound(data, rate as usize, minimum);
                if data <= 255 && data + bound <= 255 {
                    worst_parity = worst_parity.max(bound);
                }
                let image = data * shard - BASE_FRAME_HEADER_BYTES;
                let wire = (data + worst_parity) * (packet_size + WIRE_OVERHEAD);
                assert_eq!(
                    wire_bytes_for_image(
                        image,
                        packet_size,
                        rate,
                        minimum,
                        BASE_FRAME_HEADER_BYTES
                    ),
                    wire,
                    "rate={rate} min={minimum} data={data}"
                );
                assert_eq!(
                    image_bytes_with_header(
                        wire,
                        packet_size,
                        rate,
                        minimum,
                        BASE_FRAME_HEADER_BYTES
                    ),
                    image,
                    "rate={rate} min={minimum} data={data}"
                );
                assert!(
                    image_bytes_with_header(
                        wire - 1,
                        packet_size,
                        rate,
                        minimum,
                        BASE_FRAME_HEADER_BYTES
                    ) < image,
                    "rate={rate} min={minimum} data={data}"
                );
            }
        }
    }
    // Small-frame check (400 Mbps for 4 ms = 200_000 wire bytes -> 131 packets at 1392+134):
    // 109 data + 22 critical parity = 131 packets (never over-reserves parity for packets > 109).
    let wire_4ms = 200_000;
    assert_eq!(
        image_bytes(wire_4ms, packet_size, 20),
        109 * shard - BASE_FRAME_HEADER_BYTES
    );
}

#[test]
fn capture_timestamp_header_moves_pyrowave_record_boundaries() {
    let shard = 64;
    let extended_header = frame_header_bytes(true);
    assert_eq!(extended_header, 16);
    let bitstream = frame(&[(0, 12), (1, 12), (2, 12), (3, 12), (4, 12), (5, 12)]);
    let framed = record_frame_with_header(&bitstream, shard, 4096, false, extended_header).unwrap();
    let aligned = layout_with_header(&framed, shard, extended_header).unwrap();
    assert!(aligned.starts.len() > 1);
    assert!(aligned.starts.iter().all(|&starts| starts));
    let unaligned = layout_with_header(&framed, shard, BASE_FRAME_HEADER_BYTES).unwrap();
    assert_ne!(unaligned.starts, aligned.starts);
    assert_eq!(
        max_frame_bytes_for_header(256, true, BASE_FRAME_HEADER_BYTES)
            - max_frame_bytes_for_header(256, true, extended_header),
        CAPTURE_TIMING_BYTES
    );
}

#[test]
fn record_budgets_reserve_the_negotiated_representable_minimum() {
    let period = Duration::from_secs_f64(1. / 60.);
    for minimum in [2, 24, 44, 255] {
        for rate in [1, 20, 100, 255] {
            let kbps = 80_000;
            let allowance = (f64::from(kbps) * 125. * period.as_secs_f64()) as usize;
            let packets = allowance / (1392 + WIRE_OVERHEAD);
            let image = budget_with_minimum(kbps, period, 1392, true, rate, minimum);
            let data = (image + 8).div_ceil(1376);
            for critical in 1..=data.min(255) {
                let fec = parity(critical, rate as usize, minimum);
                if critical + fec <= 255 {
                    assert!(data + fec <= packets);
                }
            }
        }
    }
}
#[test]
fn record_budget_is_the_wire_rate_less_overhead_and_parity() {
    // The GPU end-to-end test's 40 dB control for 1080p 4:4:4 needs about
    // 3.3 MB of picture. A record budget is a wire budget, so 1 Gbps
    // allows 2.08 MB per frame and leaves 4:4:4 at 42.8/37.3/36.6 dB:
    // that is the rate, not a codec fault. The control runs at 2 Gbps.
    let period = Duration::from_secs_f64(1. / 60.);
    for (kbps, least, most) in [
        (1_000_000, 1_700_000, 1_900_000),
        (2_000_000, 3_500_000, 3_900_000),
    ] {
        let image = budget(kbps, period, 1392, true, 20);
        let wire = (f64::from(kbps) * 125. * period.as_secs_f64()) as usize;
        assert!((least..=most).contains(&image), "{kbps}: {image}");
        assert!(image < wire, "{kbps}: {image} of {wire}");
    }
}
#[test]
fn critical_parity_bound_covers_every_adaptive_percentage() {
    for minimum in [2, 24, 42, 44, 255] {
        for critical in 0..=256 {
            let mut maximum = 0;
            for percentage in 0..=255 {
                let parity = parity(critical, percentage, minimum);
                if critical + parity <= 255 {
                    maximum = maximum.max(parity);
                }
                assert_eq!(
                    critical_parity_bound(critical, percentage, minimum),
                    maximum,
                    "{critical}/{percentage}/{minimum}"
                );
            }
        }
    }
}
#[test]
fn a_lower_adaptive_percentage_cannot_exceed_the_reserved_wire_budget() {
    let packet_size = 1392;
    let allowance = 254 * (packet_size + WIRE_OVERHEAD);
    let image = image_bytes_with_minimum(allowance, packet_size, 120, 2);
    let data = (image + 8).div_ceil(packet_size - 16);
    for critical in 1..=data {
        for percentage in 0..=120 {
            let blocks = plan(data, critical, percentage, 2, 0, 0).unwrap();
            let packets: usize = blocks
                .iter()
                .map(|block| block.data + parity(block.data, block.percentage, 2))
                .sum();
            assert!(
                packets * (packet_size + WIRE_OVERHEAD) <= allowance,
                "{critical}/{percentage}: {packets} packets"
            );
        }
    }
}
#[test]
fn aligned_frame_cost_reserves_parity_restored_by_adaptation() {
    let original = frame(
        &(0..48)
            .map(|index| (index, 6100))
            .chain((48..98).map(|index| (index, 700)))
            .collect::<Vec<_>>(),
    );
    let packet_size = 1392;
    let aligned = record_frame(
        &original,
        aligned_payload(packet_size),
        max_frame_bytes(packet_size, true),
    )
    .unwrap();
    let critical = layout(&aligned, aligned_payload(packet_size))
        .unwrap()
        .critical_shards;
    assert_eq!(critical, 213);
    let data = (aligned.len() + 8).div_ceil(packet_size - 16);
    let maximum = data + critical_parity_bound(critical, 20, 2);
    let allowance = 437_500;
    assert!(data * (packet_size + WIRE_OVERHEAD) <= allowance);
    assert!(maximum * (packet_size + WIRE_OVERHEAD) > allowance);
    for percentage in 0..=20 {
        let mut packetizer = crate::packet::VideoPacketizer {
            sequence: 0,
            iv_counter: 0,
            frame: 1,
            packet_size,
            fec_percent: 0,
            min_fec: 2,
            key: Some([42; 16]),
        };
        let packets = packetizer
            .encode_pyrowave(
                &aligned,
                0,
                0,
                crate::packet::PyrowaveFec {
                    records: true,
                    critical_percentage: percentage,
                    detail_percentage: 0,
                    wire_budget: 0,
                    ipv6: true,
                },
            )
            .unwrap();
        let wire: usize = packets
            .iter()
            .map(|packet| packet.len() + crate::network_pacing::overhead(true))
            .sum();
        assert!(wire <= maximum * (packet_size + WIRE_OVERHEAD));
        if percentage == 19 {
            assert!(wire > allowance);
        }
    }
}
#[test]
fn a_viable_frame_budget_stays_viable_as_bitrate_increases() {
    for records in [false, true] {
        for rate in [1, 20, 100, 255] {
            for minimum in [2, 24, 255] {
                let mut viable = false;
                for kbps in (0..10_000).step_by(13) {
                    let image = budget_with_minimum(
                        kbps,
                        Duration::from_secs_f64(1. / 60.),
                        1392,
                        records,
                        rate,
                        minimum,
                    );
                    assert!(!viable || image >= 16, "{records}/{rate}/{minimum}/{kbps}");
                    viable |= image >= 16;
                }
            }
        }
    }
}
/// Nonary's Moonlight calibrates a total wire rate and converts it to a
/// picture allowance with Vibeshine's `pyrowave_bandwidth.h`; the host
/// must make the same conversion. Values from that header, compiled.
#[test]
fn a_wire_allowance_holds_the_picture_vibeshine_computes() {
    for (wire, percentage, image) in [
        (833_333, 20, 692_120),
        (5_000, 20, 1_368),
        (1526 * 3, 20, 1_368),
        (1526 * 300, 20, 353_624),
        (3_333_333, 20, 2_946_008),
        (100, 20, 0),
        (833_333, 0, 751_288),
        (833_333, 50, 634_328),
    ] {
        assert_eq!(
            image_bytes(wire, 1392, percentage),
            image,
            "{wire} at {percentage}%"
        );
    }
    // 1080p60 and 4K120 at the same total: each frame gets its share.
    assert_eq!(
        budget(500_000, Duration::from_secs_f64(1. / 60.), 1392, true, 20),
        image_bytes(1_041_666, 1392, 20)
    );
    assert_eq!(
        budget(
            2_000_000,
            Duration::from_secs_f64(1. / 120.),
            1392,
            true,
            20
        ),
        image_bytes(2_083_333, 1392, 20)
    );
}
#[test]
fn a_scene_cut_gets_no_more_than_one_frame_budget_so_it_needs_no_frame_cap() {
    // The AMF cap holds a conventional recovery frame to full four-block
    // FEC but never below two nominal frames. PyroWave's rate control
    // already gives every picture, a cut included, at most one frame's
    // share of the bitrate, with its parity inside the plan the
    // packetizer builds, so that cap could never bind here.
    for records in [false, true] {
        for fec in [0, 20, 50] {
            for kbps in [20_000, 250_000, 1_000_000, 4_000_000] {
                for fps in [60., 120., 240.] {
                    let period = Duration::from_secs_f64(1. / fps);
                    let nominal = (f64::from(kbps) * 125. * period.as_secs_f64()) as usize;
                    let picture = budget_with_minimum(kbps, period, 1392, records, fec, 2);
                    assert!(picture <= nominal, "{kbps} kbps {fps} fps {fec} %");
                    assert!(picture <= max_frame_bytes(1392, records && fec > 0));
                }
            }
        }
    }
}
#[test]
fn a_new_picture_after_a_repeat_keeps_a_full_frame_budget() {
    let ms = Duration::from_millis;
    let start = Instant::now();
    let mut interval = Interval::new(ms(10), false);
    assert_eq!(interval.next(start, false), ms(10));
    // A game at 50 fps: each picture pays for its whole gap, as before.
    assert_eq!(interval.next(start + ms(20), false), ms(20));
    // A still picture repeated at 20 fps pays for the time since the last encode.
    assert_eq!(interval.next(start + ms(70), true), ms(50));
    // The game's next picture 2 ms after the repeat gets a whole period, not 2 ms.
    assert_eq!(interval.next(start + ms(72), false), ms(10));
    // One period after the repeat it gets that period.
    assert_eq!(interval.next(start + ms(122), true), ms(50));
    assert_eq!(interval.next(start + ms(134), false), ms(12));
    // Repeats close together stay small: they show nothing new.
    assert_eq!(interval.next(start + ms(136), true), ms(2));

    let mut stable = Interval::new(ms(10), true);
    stable.next(start, false);
    assert_eq!(stable.next(start + ms(50), true), ms(10));
    assert_eq!(stable.next(start + ms(53), false), ms(10));
    assert_eq!(stable.next(start + ms(58), false), ms(5));
}
#[test]
fn steady_slower_source_scales_budget_within_60hz_burst_cap_without_pause_bursts() {
    let us = Duration::from_micros;
    let start = Instant::now();
    // 120 Hz stream (8333 us nominal): isolated pause after 120 fps frames must not burst.
    let nominal_120 = us(8_333);
    let mut interval = Interval::new(nominal_120, true);
    let mut t = start;
    assert_eq!(interval.next(t, false), nominal_120);
    for _ in 0..4 {
        t += nominal_120;
        assert_eq!(interval.next(t, false), nominal_120);
    }
    t += Duration::from_millis(80);
    assert_eq!(
        interval.next(t, false),
        nominal_120,
        "isolated pause stays capped to one stream period"
    );

    // Steady 30 fps source (33.3 ms) on 120 Hz stream: after 4 slow gaps, scales up to 16.667 ms.
    let mut slow = Interval::new(nominal_120, true);
    let mut t = start;
    assert_eq!(slow.next(t, false), nominal_120);
    for step in 0..3 {
        t += us(33_333);
        assert_eq!(
            slow.next(t, false),
            nominal_120,
            "step {step} waits for 4 steady slow gaps"
        );
    }
    t += us(33_333);
    assert_eq!(
        slow.next(t, false),
        us(16_667),
        "steady 30 fps on 120 Hz caps at 1/60 s"
    );
    // Repeats stay capped at one nominal period and don't break steady scaling for fresh frames.
    t += us(10_000);
    assert_eq!(slow.next(t, true), nominal_120);
    t += us(23_333);
    assert_eq!(slow.next(t, false), us(16_667));
    // Returning to 120 fps snaps the cap back immediately on the first fast frame.
    t += nominal_120;
    assert_eq!(slow.next(t, false), nominal_120);

    // 240 Hz stream (4167 us nominal) with steady 60 fps source scales up to 4x (~16.667 ms).
    let nominal_240 = us(4_167);
    let mut high_hz = Interval::new(nominal_240, true);
    let mut t = start;
    high_hz.next(t, false);
    for _ in 0..4 {
        t += us(16_667);
        high_hz.next(t, false);
    }
    t += us(16_667);
    assert_eq!(high_hz.next(t, false), us(16_667));

    // 60 Hz stream (16.667 ms nominal) with steady 24 fps source stays at 1x nominal.
    let nominal_60 = us(16_667);
    let mut stream_60 = Interval::new(nominal_60, true);
    let mut t = start;
    stream_60.next(t, false);
    for _ in 0..5 {
        t += us(41_667);
        assert_eq!(stream_60.next(t, false), nominal_60);
    }
}
#[test]
fn aligned_records_keep_coarse_first_and_restart_after_loss() {
    let original = frame(&[(24, 40), (0, 16), (1, 60), (27, 100), (26, 12)]);
    let packed = record_frame(&original, 64, 10000).unwrap();
    assert_eq!(records(&packed).unwrap().len(), 5);
    let l = layout(&packed, 64).unwrap();
    assert!(l.critical_shards >= 2);
    assert!(l.starts[0]);
    assert_eq!(aligned_payload(1390), 0);
    assert!(record_frame(&[0; 8], 64, 10000).is_err());
    let mut bad = original;
    bad[8..12].copy_from_slice(&0x10000u32.to_le_bytes());
    assert!(record_frame(&bad, 64, 10000).is_err());
}
#[test]
fn critical_and_adaptive_parity_obey_wire_and_block_limits() {
    let maximum = plan(4000, 0, 20, 2, 0, 0).unwrap();
    assert_eq!(maximum.len(), 4);
    assert_eq!(maximum.iter().map(|b| b.data).sum::<usize>(), 4000);
    assert!(maximum.iter().all(|b| b.data <= 1023 && b.percentage == 0));
    for total in [1, 100, 800, 2000, 3000] {
        let p = plan(total, 2, 20, 2, 50, 100).unwrap();
        assert_eq!(p.iter().map(|b| b.data).sum::<usize>(), total);
        assert!(p.len() <= 4);
        assert!(
            p.iter()
                .map(|b| parity(b.data, b.percentage, 2))
                .sum::<usize>()
                <= 102
        );
    }
    assert_eq!(
        plan(1000, 0, 20, 2, 0, 0)
            .unwrap()
            .iter()
            .map(|b| parity(b.data, b.percentage, 2))
            .sum::<usize>(),
        0
    );
}
#[test]
fn detail_fec_matches_pre_pipeline_decisions() {
    let mut controller = DetailFec::new(120_000);
    let start = Instant::now();
    let mut elapsed = Duration::ZERO;
    for i in 0..80u32 {
        let order = if i % 2 == 0 {
            [0, 30, 31, 32]
        } else {
            [32, 31, 0, 30]
        };
        let mut raw = frame(&order.map(|index| (index, 20)));
        raw[3] |= ((i % 8) << 4) as u8;
        for (at, index) in order.into_iter().enumerate() {
            let offset = 8 + at * 20;
            raw[offset + 3] |= ((i % 8) << 4) as u8;
            if ((20..40).contains(&i) && index == 30) || ((40..50).contains(&i) && index >= 31) {
                raw[offset + 8..offset + 20].fill(i as u8);
            }
        }
        elapsed += Duration::from_millis(match i {
            60 => 8,
            79 => 100,
            _ => 20,
        });
        // Captured with the ordered map: sequence changes and record order
        // do not alter stability, while motion and nominal cadence reset it.
        let expected = match i {
            14..40 => (50, 2_000_000),
            74 => (50, 1_947_223),
            75 => (50, 1_957_778),
            76 => (50, 1_966_223),
            77 => (50, 1_972_978),
            78 => (50, 1_978_382),
            79 => (50, 3_582_706),
            _ => (0, 0),
        };
        assert_eq!(
            controller
                .observe(&raw, None, start + elapsed, 800_000)
                .unwrap(),
            expected,
            "frame {i}"
        );
    }
}
#[test]
fn low_cadence_static_detail_gets_parity_and_motion_disables_it() {
    let mut controller = DetailFec::new(120000);
    let start = Instant::now();
    let same = frame(&[(0, 16), (30, 20)]);
    let mut decision = (0, 0);
    for i in 0..20 {
        decision = controller
            .observe(&same, None, start + Duration::from_millis(i * 20), 800000)
            .unwrap();
    }
    assert_eq!(decision.0, 50);
    assert!(decision.1 <= 2_000_000);
    assert_eq!(
        controller
            .observe(
                &frame(&[(0, 20), (30, 24)]),
                None,
                start + Duration::from_millis(400),
                800000
            )
            .unwrap(),
        (0, 0)
    );
}

/// Issue #113: at 8192-byte packets the frame limits and the picture budget
/// scale, so a frame the stock packet size caps at ~1.84 Gbps keeps its bytes.
#[test]
fn jumbo_packets_scale_the_frame_budget() {
    let max = usize::from(rubylight_protocol::video_packet::MAX_VIDEO_PACKET);
    assert_eq!(max, 8192);
    assert_eq!(aligned_payload(max), 8176);
    assert_eq!(max_frame_bytes(max, false), 8176 * 4000 - 8);
    assert_eq!(max_frame_bytes(max, true), 8176 * 3000 - 8);
    let period = Duration::from_secs_f64(1. / 60.);
    // 3 Gbps: the stock packet size's critical-FEC cap binds, the jumbo one does not.
    let stock = budget(3_000_000, period, 1392, true, 20);
    let jumbo = budget(3_000_000, period, max, true, 20);
    assert_eq!(stock, max_frame_bytes(1392, true) * 95 / 100, "{stock}");
    assert!(jumbo > 5_500_000 && jumbo < 6_000_000, "{jumbo}");
    assert!(jumbo <= max_frame_bytes(max, true) * 95 / 100);
    // A larger packet carries more picture in the same wire allowance at a high
    // rate, where the fixed parity shards cost less of it.
    let allowance = 3_000_000 * 125 / 60;
    assert!(image_bytes(allowance, max, 20) > image_bytes(allowance, 1392, 20));
}

/// The plan a frame gets is the one its shards, percentages and wire room
/// always decided: the parity results the plan now computes once, and the
/// capacities it no longer rescans per shard, change no decision. The
/// reference is the plan as it read before, parity call for parity call.
#[test]
fn a_plan_reusing_parity_results_is_the_plan_the_parities_decide() {
    fn reference(
        total: usize,
        critical: usize,
        rate: usize,
        minimum: usize,
        detail: usize,
        extra: usize,
    ) -> Result<Vec<FecBlock>> {
        if total == 0 || total > 4000 || rate > 255 || minimum > 255 {
            bail!("invalid PyroWave FEC plan");
        }
        let critical = critical.min(total);
        let mut out = vec![];
        if critical == 0 || rate == 0 || critical + parity(critical, rate, minimum) > 255 {
            split(&mut out, total, 4);
        } else {
            out.push(FecBlock {
                data: critical,
                percentage: rate,
            });
            let fine = total - critical;
            let detail = detail.min(50);
            let mut extra = extra.min(parity(fine, detail, 0));
            let capacity = |rate| {
                (1..=255)
                    .rev()
                    .find(|&data| data + parity(data, rate, minimum) <= 255)
                    .unwrap_or(0)
            };
            for percentage in (1..=detail).rev() {
                let cap = capacity(percentage);
                if cap == 0 || fine == 0 {
                    continue;
                }
                let count = fine.div_ceil(cap);
                if count > 3 {
                    continue;
                }
                let candidate: Vec<_> = (0..count)
                    .map(|i| FecBlock {
                        data: fine / count + usize::from(i < fine % count),
                        percentage,
                    })
                    .collect();
                if candidate
                    .iter()
                    .all(|b| b.data + parity(b.data, b.percentage, minimum) <= 255)
                    && candidate
                        .iter()
                        .map(|b| parity(b.data, b.percentage, minimum))
                        .sum::<usize>()
                        <= extra
                {
                    out.extend(candidate);
                    return Ok(out);
                }
            }
            let base = parity(critical, rate, minimum);
            if detail > 0 && extra > 0 {
                let mut leading = critical;
                while leading < total.min(capacity(rate))
                    && leading + 1 + parity(leading + 1, rate, minimum) <= 255
                    && parity(leading + 1, rate, minimum).saturating_sub(base) <= extra
                {
                    leading += 1;
                }
                out[0].data = leading;
                extra -= parity(leading, rate, minimum).saturating_sub(base);
                let mut remaining = total - leading;
                while remaining > 0 && out.len() < 4 {
                    let mut data = remaining.min(capacity(detail));
                    while data > 0
                        && (parity(data, detail, minimum) > extra
                            || data + parity(data, detail, minimum) > 255)
                    {
                        data -= 1;
                    }
                    if data == 0 || remaining - data > (3 - out.len()) * 1023 {
                        break;
                    }
                    out.push(FecBlock {
                        data,
                        percentage: detail,
                    });
                    extra -= parity(data, detail, minimum);
                    remaining -= data;
                }
                if remaining > 0 {
                    let slots = 4 - out.len();
                    split(&mut out, remaining, slots);
                }
            } else {
                split(&mut out, fine, 3);
            }
        }
        if out.len() > 4
            || out.iter().any(|b| {
                b.data > 1023
                    || (b.percentage > 0 && b.data + parity(b.data, b.percentage, minimum) > 255)
            })
        {
            bail!("PyroWave frame exceeds FEC capacity");
        }
        Ok(out)
    }
    for total in [1usize, 63, 255, 256, 1023, 1024, 4000] {
        for critical in [0usize, 1, 12, 255, 300, total] {
            for rate in [0usize, 1, 20, 100, 255] {
                for minimum in [0usize, 2, 3, 255] {
                    for detail in [0usize, 1, 20, 50, 255] {
                        for extra in [0usize, 2, 100, 100_000] {
                            let case = format!(
                                "total {total} critical {critical} rate {rate} \
                                 minimum {minimum} detail {detail} extra {extra}"
                            );
                            assert_eq!(
                                plan(total, critical, rate, minimum, detail, extra)
                                    .map_err(|error| error.to_string()),
                                reference(total, critical, rate, minimum, detail, extra)
                                    .map_err(|error| error.to_string()),
                                "{case}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn cached_row_steps_reuses_table_across_rotating_frame_sequence_numbers() {
    let mut frame0 = [0u8; 8];
    let geometry = 1919u32 | (1079u32 << 14);
    frame0[..4].copy_from_slice(&(geometry | (1u32 << 28)).to_le_bytes());
    let first = super::cached_row_steps(&frame0);
    for seq in 0u32..8 {
        let mut next = [0u8; 8];
        next[..4].copy_from_slice(&(geometry | (seq << 28)).to_le_bytes());
        let cached = super::cached_row_steps(&next);
        assert!(std::sync::Arc::ptr_eq(&first, &cached), "seq {seq}");
    }
}

#[test]
fn gf16_aligned_payload_uses_slice_bytes_and_zero_fec_keeps_full_packet_budget() {
    use crate::fec_gf16::FecScheme;
    assert_eq!(
        super::aligned_payload_for_header_and_scheme(1024, 8, FecScheme::Gf8),
        1008
    );
    assert_eq!(
        super::aligned_payload_for_header_and_scheme(1024, 8, FecScheme::Gf16),
        1000
    );
    let zero_fec = super::budget_with_header_and_scheme(
        10_000,
        Duration::from_millis(16),
        1024,
        true,
        0,
        4,
        8,
        FecScheme::Gf16,
    );
    let with_fec = super::budget_with_header_and_scheme(
        10_000,
        Duration::from_millis(16),
        1024,
        true,
        10,
        4,
        8,
        FecScheme::Gf16,
    );
    assert!(zero_fec > with_fec);
    // At 0% FEC, varying `minimum` must not shrink the GF(2^16) budget.
    let zero_fec_high_min = super::budget_with_header_and_scheme(
        10_000,
        Duration::from_millis(16),
        1024,
        true,
        0,
        16,
        8,
        FecScheme::Gf16,
    );
    assert_eq!(zero_fec, zero_fec_high_min);
    assert_eq!(super::gf16_whole_frame_fec_percentage(0), 0);
    assert_eq!(super::gf16_whole_frame_fec_percentage(1), 1);
    assert_eq!(super::gf16_whole_frame_fec_percentage(20), 2);
    assert_eq!(super::gf16_whole_frame_fec_percentage(40), 5);
    assert_eq!(super::gf16_whole_frame_fec_percentage(100), 5);
}

#[test]
fn large_moving_detail_fec_fast_rejects_and_recovers_once_static() {
    let mut fec = super::fec::DetailFec::new(60_000);
    let t0 = Instant::now();
    let count = 256usize;
    let recs: Vec<super::Record> = (0..count)
        .map(|i| super::Record {
            index: i as u32,
            offset: i * 64,
            size: 64,
        })
        .collect();
    let mut frame = vec![0u8; count * 64];

    // >128 records keeps changing across frames: must never emit static detail boost.
    let mut t = t0;
    for step in 0..8u8 {
        t += Duration::from_millis(16);
        for i in 0..count {
            frame[i * 64] = (i as u8).wrapping_add(step);
        }
        let (detail_pct, _) = fec
            .observe(&frame, Some(&recs), t, 20_000)
            .expect("valid records");
        assert_eq!(
            detail_pct, 0,
            "moving 256-record frame {step} should fast-reject"
        );
    }

    // Once all 256 records stabilize, DetailFec emits non-zero static detail once held across interval.
    assert_eq!(
        fec.observe(&frame, Some(&recs), t + Duration::from_millis(16), 20_000)
            .unwrap()
            .0,
        0
    );
    let settled = (0..12).any(|k| {
        fec.observe(
            &frame,
            Some(&recs),
            t + Duration::from_millis(32 + k * 50),
            20_000,
        )
        .unwrap()
        .0 > 0
    });
    assert!(settled, "static 256-record scene must trigger DetailFec");
}

#[test]
fn stable_interval_repeat_and_fresh_cadence_does_not_overshoot_budget() {
    let mut interval = super::Interval::new(Duration::from_millis(16), true);
    let t0 = Instant::now();
    let mut t = t0;
    // Warm up into stable cadence.
    for _ in 0..30 {
        t += Duration::from_millis(16);
        let _ = interval.next(t, false);
    }

    // Alternate repeat frames right before fresh frames across 120/240 Hz-like timing:
    // cumulative allocated budget over 10 fresh cycles must not materially exceed elapsed time.
    let mut total_budget = Duration::ZERO;
    let start = t;
    for _ in 0..10 {
        t += Duration::from_millis(13);
        total_budget += interval.next(t, true);
        t += Duration::from_millis(3);
        total_budget += interval.next(t, false);
    }
    let elapsed = t.saturating_duration_since(start);
    assert!(
        total_budget <= elapsed + Duration::from_millis(16),
        "spent repeat budgets must be deducted from next fresh gap: budget={total_budget:?} elapsed={elapsed:?}"
    );
}
