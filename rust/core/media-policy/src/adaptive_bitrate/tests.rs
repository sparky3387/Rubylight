use super::*;

#[test]
fn fec_rounding_audio_encryption_and_headers_fit_the_same_wire_ceiling() {
    for size in [256, 1024, 1400] {
        for fec in [0, 5, 20, 50, 100] {
            let stream = Negotiated {
                packet_size: size,
                min_fec: 2,
                encryption: 2,
                audio_channels: 8,
                audio_quality: true,
                ..Default::default()
            };
            let budget = WireBudget::of(&stream);
            let period = Duration::from_secs_f64(1. / 120.);
            let rate = budget.encoder_kbps(30_000_000, 100_000, fec, period);
            assert!(budget.video_bps(rate, fec, period) + budget.audio_bps <= 30_000_000);
        }
    }
}

#[test]
fn capture_timing_can_add_a_shard_to_the_wire_budget() {
    // At 8 ms a kbps buys one byte. Both header sizes cross a different
    // boundary for the very same encoder rate.
    let period = Duration::from_millis(8);
    let stream = Negotiated {
        packet_size: 1392,
        min_fec: 2,
        ..Default::default()
    };
    let base = WireBudget::of(&stream);
    let timed = WireBudget::of(&Negotiated {
        capture_timing: true,
        ..stream
    });
    let rate = 100 * 1376 - 8;
    let packet_bps = (1392 + 16 + 86) * 1000;
    assert_eq!(base.video_bps(rate, 20, period), 120 * packet_bps);
    assert_eq!(timed.video_bps(rate, 20, period), 122 * packet_bps);
    assert_eq!(
        timed.encoder_kbps(base.total_bps(rate, 20, period), rate, 20, period),
        rate - 8
    );
}

#[test]
fn wire_budget_accounts_for_passthrough_audio_codecs() {
    use rubylight_protocol::audio_ext::{CODEC_AC3, CODEC_EAC3, CODEC_OPUS, CODEC_PCM};
    let budget_for = |audio_codec, audio_channels, audio_quality| {
        WireBudget::of(&Negotiated {
            audio_codec,
            audio_channels,
            audio_quality,
            ..Default::default()
        })
        .audio_bps
    };
    // Opus: channels * (256 or 96) kbps * 1500 + 500_000.
    assert_eq!(budget_for(0, 6, false), 6 * 96 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_OPUS, 8, true), 8 * 256 * 1500 + 500_000);
    // PCM: 48 kHz * 16-bit * channels = 768 kbps/ch.
    assert_eq!(budget_for(CODEC_PCM, 2, false), 2 * 768 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_PCM, 12, false), 12 * 768 * 1500 + 500_000);
    // AC3: negotiated per-channel + quality bitrate (640/384 kbps for 5.1, 192/128 kbps for stereo).
    assert_eq!(budget_for(CODEC_AC3, 6, true), 640 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_AC3, 6, false), 384 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_AC3, 2, true), 192 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_AC3, 2, false), 128 * 1500 + 500_000);
    // E-AC3: chunked HQ/std (768/384 for 5.1, 1024/512 for 7.1) and unchunked x-ss-audio (384/192 for 5.1).
    assert_eq!(budget_for(CODEC_EAC3, 6, true), 768 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_EAC3, 6, false), 384 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_EAC3, 8, true), 1024 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_EAC3, 8, false), 512 * 1500 + 500_000);
    assert_eq!(budget_for(CODEC_EAC3, 12, false), 1536 * 1500 + 500_000);

    let unchunked_hq = WireBudget::of(&Negotiated {
        audio_codec: CODEC_EAC3,
        audio_channels: 6,
        audio_quality: true,
        audio_unchunked: true,
        ..Default::default()
    })
    .audio_bps;
    assert_eq!(unchunked_hq, 384 * 1500 + 500_000);
    let unchunked_std = WireBudget::of(&Negotiated {
        audio_codec: CODEC_EAC3,
        audio_channels: 6,
        audio_quality: false,
        audio_unchunked: true,
        ..Default::default()
    })
    .audio_bps;
    assert_eq!(unchunked_std, 192 * 1500 + 500_000);
}

#[test]
fn wire_budget_encoder_kbps_crosses_the_four_block_fec_off_cliff() {
    let stream = Negotiated {
        codec: 1,
        packet_size: 1392,
        min_fec: 2,
        fps: 60,
        rate_millihz: 60_000,
        bitrate_kbps: 700_000,
        ..Default::default()
    };
    let budget = WireBudget::of(&stream);
    let period = Duration::from_secs_f64(1. / 60.);
    // Just above the 4x255-shard FEC-off threshold (~669 Mbps at 60 fps / 1392 B, where
    // room < 4*min_fec drops parity to 0), total shards dip from 1020 to ~1015, so wire
    // demand dips below a lower bitrate that still fills all 1020 shards with 20% FEC.
    let above_cliff = 670_000u32;
    let below_cliff = 560_000u32;
    let wire_above = budget.video_bps(above_cliff, 20, period);
    let wire_below = budget.video_bps(below_cliff, 20, period);
    assert!(
        wire_above < wire_below,
        "expected cliff dip: above={wire_above} below={wire_below}"
    );
    // With total allowance sized for `above_cliff` (strictly below `below_cliff`'s total wire
    // cost), `encoder_kbps` must find the higher bitrate above the cliff instead of stopping below.
    let total = budget.total_bps(above_cliff, 20, period);
    assert!(total < budget.total_bps(below_cliff, 20, period));
    let chosen = budget.encoder_kbps(total, 700_000, 20, period);
    assert!(
        chosen >= above_cliff,
        "expected chosen >= {above_cliff}, got {chosen}"
    );
    assert!(budget.video_bps(chosen, 20, period) + budget.audio_bps <= total);
}

#[test]
fn gf8_round_trips_every_parity_step_to_the_highest_affordable_rate() {
    // At 8 Hz one kbps adds 15.625 bytes. Sweep every rate once to build
    // an independent maximum for each distinct wire cost, including dips.
    for (packet_size, fec) in [(1024, 50), (768, 50), (1392, 20)] {
        let budget = WireBudget::of(&Negotiated {
            packet_size,
            min_fec: 2,
            encryption: 2,
            ..Default::default()
        });
        let period = Duration::from_millis(125);
        let top = 100_000;
        let mut costs = std::collections::BTreeMap::new();
        for kbps in 1..=top {
            costs.insert(budget.total_bps(kbps, fec, period), kbps);
        }
        let mut best = 0;
        for (total, kbps) in costs {
            best = best.max(kbps);
            let chosen = budget.encoder_kbps(total, top, fec, period);
            assert_eq!(
                chosen, best,
                "packet={packet_size}, fec={fec}, total={total}"
            );
            assert!(budget.total_bps(chosen, fec, period) <= total);
        }
    }
}

#[test]
fn wire_budget_with_gf16_stays_monotonic_past_four_block_threshold() {
    let stream = Negotiated {
        codec: 1,
        packet_size: 1392,
        min_fec: 2,
        fps: 60,
        rate_millihz: 60_000,
        bitrate_kbps: 800_000,
        fec_gf16: true,
        ..Default::default()
    };
    let budget = WireBudget::of(&stream);
    let period = Duration::from_secs_f64(1. / 60.);
    let at_560 = budget.video_bps(560_000, 20, period);
    let at_670 = budget.video_bps(670_000, 20, period);
    assert!(
        at_670 > at_560,
        "GF(2^16) keeps full 20% parity past the GF(2^8) 4-block cutoff: 670={at_670} 560={at_560}"
    );
    let total = budget.total_bps(670_000, 20, period);
    let chosen = budget.encoder_kbps(total, 800_000, 20, period);
    assert!(
        (670_000..=671_000).contains(&chosen),
        "expected highest packet-quantized bitrate matching 670 Mbps budget, got {chosen}"
    );
    assert!(budget.video_bps(chosen, 20, period) + budget.audio_bps <= total);
}

#[test]
fn pyrowave_minimum_encoder_kbps_respects_fec_gf16() {
    let period = Duration::from_secs_f64(1. / 60.);
    let base = Negotiated {
        codec: 3,
        pyrowave_records: true,
        packet_size: 1392,
        min_fec: 2,
        fec_gf16: false,
        ..Default::default()
    };
    let gf8 = WireBudget::of(&base);
    let gf16 = WireBudget::of(&Negotiated {
        fec_gf16: true,
        ..base
    });
    let min_gf8 = gf8.minimum_encoder_kbps(100_000, 20, period).unwrap();
    let min_gf16 = gf16.minimum_encoder_kbps(100_000, 20, period).unwrap();
    assert!(
        crate::pyrowave::budget_with_minimum_for(
            min_gf16,
            period,
            1392,
            true,
            20,
            2,
            crate::fec_gf16::FecScheme::Gf16,
        ) >= 16
    );
    assert!(
        crate::pyrowave::budget_with_minimum_for(
            min_gf16 - 1,
            period,
            1392,
            true,
            20,
            2,
            crate::fec_gf16::FecScheme::Gf16,
        ) < 16
    );
    assert!(
        min_gf16 > min_gf8,
        "GF(2^16) needs an extra parity-covered packet at minimum: gf16={min_gf16} gf8={min_gf8}"
    );
    // A ceiling between the GF8 and GF16 floors is viable for GF8 but not GF16.
    assert!(gf8.minimum_encoder_kbps(min_gf16 - 1, 20, period).is_some());
    assert_eq!(gf16.minimum_encoder_kbps(min_gf16 - 1, 20, period), None);
}
