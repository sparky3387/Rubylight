//! Tests for encoder stall backoff, cadence grid, phase lock, and wire-budget bitrate math.

use super::*;

#[test]
fn repeated_encoder_stalls_back_off_within_the_recovery_budget() {
    let limits: Vec<u64> = (0..6)
        .map(|n| encoder_stall_limit(n).as_millis() as u64)
        .collect();
    assert_eq!(limits, [250, 500, 1000, 2000, 2000, 2000]);
    assert_eq!(encoder_stall_limit(u32::MAX), Duration::from_millis(2000));
    // Four escalating attempts fit well inside the stream's recovery budget.
    assert!(limits[..4].iter().sum::<u64>() < 20_000);
}
#[test]
fn the_fec_and_audio_share_of_the_client_bitrate_is_not_a_warning() {
    let warnings = crate::TestWarnings::default();
    let client = Negotiated {
        configured_bitrate_kbps: 150_000,
        bitrate_kbps: 150_000,
        fps: 120,
        audio_channels: 2,
        ..Default::default()
    };
    for (text, warned) in [
        ("", false),
        (
            "max_bitrate=50000
",
            true,
        ),
    ] {
        let config = Config::parse(text).unwrap();
        let mut stream = client.clone();
        let uncapped = uncapped_bitrate_kbps(&stream, 0, &config);
        apply(&mut stream, 0, &config);
        // FEC and audio always take their share of the client's rate.
        assert!(stream.bitrate_kbps < client.configured_bitrate_kbps);
        report_bitrate(&warnings, uncapped, stream.bitrate_kbps, "max_bitrate");
        assert_eq!(!warnings.snapshot().is_empty(), warned, "{text}");
    }
}

#[test]
fn fec_percentage_clamps_at_eighty_instead_of_dropping_to_zero() {
    // A hand-edited file above the host-wide 80% limit (saves refuse it)
    // streams at 80, the share the budget and the packetizer both read.
    for (text, expected) in [
        ("fec_percentage=20", 20u8),
        ("fec_percentage=80", 80),
        ("fec_percentage=100", 80),
        ("fec_percentage=-5", 0),
    ] {
        let config = Config::parse(text).unwrap();
        let mut stream = Negotiated::default();
        apply(&mut stream, 0, &config);
        assert_eq!(stream.launch_fec, expected, "{text}");
    }
}

#[test]
fn bitrate_clamps_are_reported_with_requested_and_applied_values() {
    let warnings = crate::TestWarnings::default();
    let config = Config::parse("max_bitrate=25000\n").unwrap();
    report_bitrate(
        &warnings,
        900_000,
        runtime_bitrate_kbps(&config, 900_000),
        "max_bitrate and the 2 Gbps runtime cap",
    );
    assert!(warnings.snapshot()[0].message.contains("900000 to 25000"));
    report_bitrate(
        &warnings,
        2_500_000,
        runtime_bitrate_kbps(&Config::default(), 2_500_000),
        "2 Gbps runtime cap",
    );
    assert!(warnings.snapshot()[0].message.contains("2000000"));
    report_bitrate(&warnings, 20_000, 20_000, "unchanged");
    assert!(warnings.snapshot().is_empty());
}

#[test]
fn runtime_bitrate_honours_the_host_ceiling() {
    assert_eq!(runtime_bitrate_kbps(&Config::default(), 80_000), 80_000);
    assert_eq!(runtime_bitrate_kbps(&Config::default(), 900_000), 900_000);
    assert_eq!(
        runtime_bitrate_kbps(&Config::default(), 2_500_000),
        2_000_000
    );
    assert_eq!(
        runtime_bitrate_kbps_for(&Config::default(), 1, 900_000),
        900_000
    );
    assert_eq!(
        runtime_bitrate_kbps_for(&Config::default(), 3, 900_000),
        900_000
    );
    assert_eq!(
        runtime_bitrate_kbps_for(&Config::default(), 3, 2_500_000),
        2_500_000
    );
    assert_eq!(
        runtime_bitrate_kbps_for(&Config::default(), 3, 5_000_000),
        5_000_000
    );
    assert_eq!(
        runtime_bitrate_kbps_for(&Config::default(), 3, 9_000_000),
        crate::rtsp::PYROWAVE_MAX_BITRATE_KBPS
    );
    for hw_codec in [0u8, 1, 2] {
        assert_eq!(
            runtime_bitrate_kbps_for(&Config::default(), hw_codec, 5_000_000),
            crate::rtsp::MAX_BITRATE_KBPS,
            "hardware codec {hw_codec} must stay capped at 2 Gbps"
        );
    }
    let capped = Config::parse("max_bitrate=25000\n").unwrap();
    assert_eq!(runtime_bitrate_kbps(&capped, 80_000), 25_000);
    assert_eq!(runtime_bitrate_kbps(&capped, 10_000), 10_000);
    let pyrowave_capped = Config::parse("max_bitrate=750000\n").unwrap();
    assert_eq!(
        runtime_bitrate_kbps_for(&pyrowave_capped, 3, 900_000),
        750_000
    );
    for hw_codec in [0u8, 1, 2] {
        assert_eq!(
            runtime_bitrate_cap_reason(hw_codec),
            "max_bitrate and the 2 Gbps runtime cap"
        );
    }
    assert_eq!(
        runtime_bitrate_cap_reason(3),
        "max_bitrate and the 8 Gbps runtime cap"
    );
}

#[test]
fn pyrowave_5_to_8_gbps_u64_bps_math_and_hw_codec_cap() {
    let config = Config::default();
    for requested in [2_831_156u32, 5_000_000, 8_000_000] {
        let mut pyro = Negotiated {
            width: 2560,
            height: 1440,
            fps: 240,
            rate_millihz: 240_000,
            codec: 3,
            pyrowave_records: true,
            bitrate_kbps: 100_000,
            configured_bitrate_kbps: requested,
            packet_size: 8192,
            ..Default::default()
        };
        apply(&mut pyro, 240_000, &config);
        // PyroWave deducts audio*1.5 + 500 Kbps; at 5–8 Gbps encoder_kbps stays > 4.99 Gbps.
        assert!(
            pyro.bitrate_kbps > requested - 2_000 && pyro.bitrate_kbps <= requested,
            "requested {requested}, got {}",
            pyro.bitrate_kbps
        );
        // Round-trip runtime_encoder_kbps / runtime_client_kbps without u32 overflow.
        assert_eq!(
            runtime_client_kbps(&pyro, pyro.bitrate_kbps),
            requested,
            "round-trip at {requested} kbps"
        );
        let explained = explain_bitrate(&pyro, &config, 0);
        assert_eq!(explained.link_ceiling_kbps, pyro.bitrate_kbps);
        // Wire-rate and pacing bps math must exceed u32::MAX cleanly in u64 (5–8 Gbps > 4.29 Gbps).
        let period = Duration::from_secs_f64(1.0 / 240.0);
        let wire_bps = crate::network_pacing::pyrowave_wire_rate_bps(
            pyro.bitrate_kbps,
            pyro.packet_size,
            true,
            period,
        );
        assert_eq!(wire_bps, u64::from(pyro.bitrate_kbps) * 1000);
        if requested >= 5_000_000 {
            assert!(wire_bps > u64::from(u32::MAX));
        }
        let budget_bytes = crate::pyrowave::budget(pyro.bitrate_kbps, period, 8192, true, 20);
        assert!(
            budget_bytes > 1_000_000,
            "budget at {requested} kbps: {budget_bytes}"
        );
        let bounds = crate::adaptive_bitrate::BitrateBounds::for_stream(&pyro, 0, true);
        assert_eq!(bounds.ceiling_kbps, pyro.bitrate_kbps);
    }

    // Hardware codecs (H.264/HEVC/AV1) remain capped at 2_000_000 Kbps even if configured higher.
    for hw_codec in [0u8, 1, 2] {
        let mut hw = Negotiated {
            codec: hw_codec,
            bitrate_kbps: 100_000,
            configured_bitrate_kbps: 5_000_000,
            ..Default::default()
        };
        apply(&mut hw, 60_000, &config);
        assert_eq!(hw.bitrate_kbps, crate::rtsp::MAX_BITRATE_KBPS);
    }
}
#[test]
fn pacing_defaults_to_arrival_and_keeps_the_grid_option() {
    assert_eq!(Pacing::from_config(&Config::default()), Pacing::Arrival);
    let grid = Config::parse("frame_pacing = grid\n").unwrap();
    assert_eq!(Pacing::from_config(&grid), Pacing::Grid);
}
#[test]
fn late_desktop_updates_keep_the_waiting_slot_and_static_resumes_do_not_burst() {
    let start = Instant::now();
    let period = Duration::from_millis(16);
    let mut cadence = Cadence::new(start, period, true);
    cadence.submitted(start);
    // No image at the next slot: checking it must not postpone a frame
    // arriving just afterward until another full refresh interval.
    assert_eq!(cadence.deadline(), start + period);
    let update = start + period + Duration::from_micros(250);
    assert!(cadence.deadline() <= update);
    cadence.submitted(update);
    assert_eq!(cadence.deadline(), start + period * 2);
    let resumed = start + Duration::from_millis(100);
    assert!(cadence.deadline() <= resumed);
    cadence.submitted(resumed);
    assert_eq!(cadence.deadline(), resumed + period);
}
#[test]
fn scheduler_overshoot_does_not_accumulate_or_allow_catch_up_submissions() {
    let start = Instant::now();
    let period = Duration::from_millis(8);
    let mut cadence = Cadence::new(start, period, true);
    for frame in 0..1000 {
        let submitted = start + period * frame + Duration::from_micros(300);
        cadence.submitted(submitted);
        assert_eq!(cadence.deadline(), start + period * (frame + 1));
    }
    let missed = cadence.deadline() + period;
    cadence.submitted(missed);
    assert_eq!(cadence.deadline(), missed + period);
    let mut unsmoothed = Cadence::new(start, period, false);
    unsmoothed.submitted(start + Duration::from_micros(300));
    assert_eq!(
        unsmoothed.deadline(),
        start + period + Duration::from_micros(300)
    );
}
#[test]
fn phase_locked_cadence_follows_the_client_period_and_falls_back_without_reports() {
    use crate::phase_sync::PhaseSync;
    use rubylight_protocol::phase_lock::{PhaseLock, Report};
    // A fake clock: every instant is the start plus an exact offset.
    let start = Instant::now();
    let nominal = Duration::from_nanos(8_333_333); // the host's 120.00 Hz
    let client_ns = 8_331_945u32; // a phone at 120.02 Hz
    let at_margin = Report {
        frames: 60,
        period_ns: client_ns,
        lead_ns: PhaseLock::DEFAULT_MARGIN_NS as i32,
        spread_ns: 0,
    }
    .encode();
    let mut sync = PhaseSync::default();
    let mut cadence = Cadence::new(start, nominal, true);
    let mut now = start;
    for frame in 0..1200u32 {
        // A report every 60 frames (about 500 ms) whose lead is already on target.
        if frame % 60 == 0 {
            assert!(sync.on_payload(now, &at_margin).is_some());
        }
        let due = cadence.deadline();
        cadence.submitted_after(now, sync.interval(now, nominal).unwrap());
        if frame > 0 {
            assert_eq!(
                cadence.deadline() - due,
                Duration::from_nanos(u64::from(client_ns))
            );
        }
        // Submitted a little after each slot; the overshoot must not accumulate.
        now = cadence.deadline() + Duration::from_micros(300);
    }
    // Ten seconds at the client's rate: 1.67 ms of drift that the host's own period
    // would have added to every frame's wait at the client.
    let locked_span = cadence.deadline() - start;
    assert_eq!(
        locked_span,
        Duration::from_nanos(u64::from(client_ns)) * 1200
    );
    assert_eq!(
        nominal * 1200 - locked_span,
        Duration::from_nanos(1_388 * 1200)
    );
    // Reports stop: after the timeout the lock is gone and the fixed period applies again.
    now = cadence.deadline() + PhaseSync::TIMEOUT;
    assert_eq!(sync.interval(now, nominal), None);
    cadence.submitted(now);
    for _ in 0..100 {
        let due = cadence.deadline();
        assert_eq!(sync.interval(due, nominal), None);
        cadence.submitted(due + Duration::from_micros(300));
        assert_eq!(cadence.deadline() - due, nominal);
    }
}
#[test]
fn without_reports_cadence_deadlines_match_the_fixed_period_exactly() {
    use crate::phase_sync::PhaseSync;
    // The cadence before phase lock, kept here as the reference.
    fn previous(due: Instant, period: Duration, smooth: bool, now: Instant) -> Instant {
        let anchored = due + period;
        if smooth && anchored > now {
            anchored
        } else {
            now + period
        }
    }
    let start = Instant::now();
    for smooth in [true, false] {
        for period in [
            Duration::from_nanos(8_333_333),
            Duration::from_nanos(16_666_667),
            Duration::from_millis(4),
        ] {
            let mut sync = PhaseSync::default();
            let mut cadence = Cadence::new(start, period, smooth);
            let mut reference = start;
            for frame in 0..1000u32 {
                // Uneven submissions: on time, late, and after a static pause.
                let late = Duration::from_micros(u64::from(frame % 7) * 400);
                let now = if frame % 97 == 0 {
                    cadence.deadline() + period * 5
                } else {
                    cadence.deadline() + late
                };
                // What the host does without a lock: no interval, the original call.
                assert_eq!(sync.interval(now, period), None);
                cadence.submitted(now);
                reference = previous(reference, period, smooth, now);
                assert_eq!(cadence.deadline(), reference, "frame {frame}");
            }
        }
    }
}
#[test]
fn without_reports_pacer_claims_match_an_untouched_pacer() {
    use crate::phase_sync::PhaseSync;
    let start = Instant::now();
    let period = Duration::from_nanos(8_333_333);
    let mut sync = PhaseSync::default();
    let mut paced = Pacer::new(start, period);
    let mut untouched = Pacer::new(start, period);
    for frame in 0..1000u32 {
        let now = start + period * frame + Duration::from_micros(u64::from(frame % 5) * 700);
        if let Some(interval) = sync.interval(now, period) {
            paced.set_period(now, interval);
        }
        assert_eq!(
            paced.allowed_at(now),
            untouched.allowed_at(now),
            "frame {frame}"
        );
        paced.claimed(now);
        untouched.claimed(now);
    }
}
#[test]
fn video_packets_always_use_the_device_request() {
    // #52: packetsize=1200 replaced the 1184 a remote IPv6 Moonlight asked for, so every
    // video packet was cut short in its receive buffer; a smaller size breaks the packets
    // Moonlight rebuilds from FEC at its own size.
    let warnings = crate::TestWarnings::default();
    for text in [
        "packetsize=1200
",
        "packetsize=512
",
        "packetsize=1401
",
    ] {
        let config = Config::parse(text).unwrap();
        for requested in [1184, 1024, 1392] {
            let mut stream = Negotiated {
                packet_size: requested,
                ..Default::default()
            };
            apply(&mut stream, 0, &config);
            assert_eq!(stream.packet_size, requested, "{text:?}");
        }
        report_packet_size(&warnings, &config);
        assert!(!warnings.snapshot().is_empty(), "{text:?}");
    }
    for text in [
        "",
        "packetsize=0
",
    ] {
        report_packet_size(&warnings, &Config::parse(text).unwrap());
        assert!(warnings.snapshot().is_empty(), "{text:?}");
    }
}
#[test]
fn configured_wire_budget_deducts_fec_and_audio_after_the_ceiling() {
    let mut stream = Negotiated {
        fps: 120,
        configured_bitrate_kbps: 20000,
        audio_channels: 6,
        ..Default::default()
    };
    apply(&mut stream, 59940, &Config::default());
    // The stream keeps its request's rate; see a_stream_runs_at_the_rate_its_request_asks_for.
    assert_eq!(stream.fps_millihz(), 120_000);
    assert_eq!(stream.bitrate_kbps, 15244);
    let config = Config::parse("max_bitrate=15000\n").unwrap();
    apply(&mut stream, 59940, &config);
    assert_eq!(stream.bitrate_kbps, 11244);
    let mut legacy = Negotiated {
        bitrate_kbps: 20000,
        ..Default::default()
    };
    apply(
        &mut legacy,
        0,
        &Config::parse("max_bitrate=25000\n").unwrap(),
    );
    assert_eq!(legacy.bitrate_kbps, 20000);
    let mut pyro = Negotiated {
        fps: 120,
        codec: 3,
        configured_bitrate_kbps: 800000,
        ..Default::default()
    };
    apply(&mut pyro, 120000, &Config::default());
    // Audio with its 50% parity and control, without generic 20% FEC, as
    // Vibeshine takes them off a PyroWave total: 96 * 3 / 2 + 500.
    assert_eq!(pyro.bitrate_kbps, 799356);
}

#[test]
fn explain_bitrate_identifies_wire_budget_and_ceiling_sources() {
    let mut configured = Negotiated {
        fps: 144,
        codec: 2,
        configured_bitrate_kbps: 80_000,
        audio_channels: 2,
        audio_quality: true,
        ..Default::default()
    };
    let default_cfg = Config::default();
    apply(&mut configured, 144_000, &default_cfg);
    assert_eq!(configured.bitrate_kbps, 62_988);
    let explained = explain_bitrate(&configured, &default_cfg, 0);
    assert_eq!(explained.requested_kbps, 80_000);
    assert_eq!(explained.fec_reserved_kbps, 16_000);
    assert_eq!(explained.audio_reserved_kbps, 512);
    assert_eq!(explained.overhead_reserved_kbps, 500);
    assert_eq!(explained.encoder_kbps, 62_988);
    assert_eq!(explained.link_ceiling_kbps, 62_988);
    assert_eq!(explained.ceiling_source, "wire_budget_after_fec_audio");

    let capped_cfg = Config::parse("max_bitrate=15000\n").unwrap();
    let mut capped = Negotiated {
        fps: 120,
        codec: 2,
        configured_bitrate_kbps: 20_000,
        audio_channels: 6,
        ..Default::default()
    };
    apply(&mut capped, 120_000, &capped_cfg);
    let explained = explain_bitrate(&capped, &capped_cfg, 15_000);
    assert_eq!(explained.ceiling_source, "host_max_bitrate");
    assert_eq!(explained.host_max_bitrate_kbps, 15_000);

    let legacy = Negotiated {
        bitrate_kbps: 20_000,
        ..Default::default()
    };
    let explained = explain_bitrate(&legacy, &default_cfg, 0);
    assert_eq!(explained.link_ceiling_kbps, 20_000);
    assert_eq!(explained.ceiling_source, "client_request");

    let mut high_bitrate = Negotiated {
        codec: 1,
        configured_bitrate_kbps: 900_000,
        ..Default::default()
    };
    apply(&mut high_bitrate, 120_000, &default_cfg);
    let explained = explain_bitrate(&high_bitrate, &default_cfg, 0);
    assert_eq!(explained.link_ceiling_kbps, high_bitrate.bitrate_kbps);
    assert!(explained.link_ceiling_kbps > 500_000);
    assert_eq!(explained.ceiling_source, "wire_budget_after_fec_audio");

    let mut codec_limited = Negotiated {
        codec: 2,
        bitrate_kbps: 2_500_000,
        ..Default::default()
    };
    let explained = explain_bitrate(&codec_limited, &default_cfg, 0);
    assert_eq!(explained.link_ceiling_kbps, 2_000_000);
    assert_eq!(explained.ceiling_source, "codec_limit");
    codec_limited.codec = 1;
    let explained = explain_bitrate(&codec_limited, &default_cfg, 0);
    assert_eq!(explained.link_ceiling_kbps, 2_000_000);
    assert_eq!(explained.ceiling_source, "codec_limit");
}
#[test]
fn a_stream_runs_at_the_rate_its_request_asks_for() {
    // Artemis's Warp launches at 60 and asks for 120 or 240; Moonlight for
    // Android launches at 120 and asks for 119 on a 120 Hz panel.
    for (launch, request, expected) in [
        (60_000, 60, 60_000),
        (60_000, 120, 120_000),
        (60_000, 240, 240_000),
        (120_000, 119, 119_000),
        // A launch without a rate leaves the request's.
        (0, 120, 120_000),
    ] {
        let mut stream = artemis_announce(request);
        apply(&mut stream, launch, &Config::default());
        assert_eq!(
            stream.fps_millihz(),
            expected,
            "launch {launch}, request {request}"
        );
    }
    // "Use the launch frame rate" keeps the previous behaviour on request.
    let limited = Config::parse("limit_framerate=true\n").unwrap();
    for request in [120, 240] {
        let mut stream = artemis_announce(request);
        apply(&mut stream, 60_000, &limited);
        assert_eq!(stream.fps_millihz(), 60_000, "request {request}");
        assert_eq!(stream.bitrate_kbps, 31_404);
    }
    let mut stream = artemis_announce(120);
    apply(&mut stream, 0, &limited);
    assert_eq!(stream.fps_millihz(), 120_000);
    // Nightjar #119: when launch carries an exact fractional rate (59.94 / 119.88 Hz)
    // and RTSP SDP only carried the rounded integer `maxFPS`, preserve the fractional rate.
    for (launch, request) in [(59_940, 60), (119_880, 120), (23_976, 24)] {
        let mut fractional = artemis_announce(request);
        apply(&mut fractional, launch, &Config::default());
        assert_eq!(fractional.fps_millihz(), launch);
    }
    // An explicit fractional SDP rate is not overwritten by a different launch rate.
    let mut explicit = Negotiated::from_sdp(b"a=x-nv-video[0].maxFPS:59940\n").unwrap();
    apply(&mut explicit, 60_000, &Config::default());
    assert_eq!(explicit.fps_millihz(), 59_940);
    // Even with `limit_framerate=true`, RTSP fractional refinement of the integer
    // launch rate (e.g. 60 -> 59.94, 120 -> 119.88) is preserved while genuine
    // rate jumps (e.g. 60 -> 119.88) are still clamped to the launch rate.
    for (launch, sdp_x100, expected) in [
        (60_000, 5994, 59_940),
        (120_000, 11988, 119_880),
        (24_000, 2398, 23_980),
        (60_000, 11988, 60_000),
    ] {
        let sdp = format!(
            "a=x-nv-video[0].maxFPS:{}\na=x-nv-video[0].clientRefreshRateX100:{sdp_x100}\n",
            (sdp_x100 + 50) / 100
        );
        let mut refined = Negotiated::from_sdp(sdp.as_bytes()).unwrap();
        apply(&mut refined, launch, &limited);
        assert_eq!(
            refined.fps_millihz(),
            expected,
            "launch {launch}, clientRefreshRateX100 {sdp_x100}"
        );
    }
}

#[test]
fn pacer_set_period_banks_accrued_credit_across_phase_lock_steps() {
    let start = Instant::now();
    let old = Duration::from_micros(16_667);
    let slower = Duration::from_micros(25_000);
    let mut pacer = Pacer::new(start, old);
    pacer.claimed(start);
    let step = start + old;
    // Exactly one old period has elapsed; stepping to a slower period must bank
    // the full frame of credit earned at `old` instead of dividing elapsed time
    // by `slower` into a -0.333 phantom deficit that delays the next frame.
    pacer.set_period(step, slower);
    pacer.claimed(step);
    let next = step + slower;
    assert_eq!(pacer.allowed_at(next), next);
    // Stepping back to a faster period must bank at `slower` instead of creating
    // a +0.50 phantom surplus that admits an early frame before `next + old`.
    pacer.set_period(next, old);
    pacer.claimed(next);
    assert!(pacer.allowed_at(next + old / 2) > next + old / 2);
    assert_eq!(pacer.allowed_at(next + old), next + old);
}
#[test]
fn a_warp_stream_request_keeps_the_clients_bitrate() {
    let config = Config::default();
    let mut plain = artemis_announce(60);
    apply(&mut plain, 60_000, &config);
    assert_eq!(plain.bitrate_kbps, 31_404);
    for warp in [2, 4] {
        let mut warped = artemis_announce(60 * warp);
        let uncapped = uncapped_bitrate_kbps(&warped, 60_000, &config);
        apply(&mut warped, 60_000, &config);
        assert_eq!(warped.bitrate_kbps, plain.bitrate_kbps, "warp {warp}");
        assert_eq!(uncapped, plain.bitrate_kbps, "warp {warp}");
    }
    // A host ceiling still applies to the client's bitrate.
    let mut capped = artemis_announce(240);
    apply(
        &mut capped,
        60_000,
        &Config::parse("max_bitrate=30000\n").unwrap(),
    );
    assert_eq!(capped.bitrate_kbps, 23_404);
}
#[derive(Debug)]
struct ClientPort {
    unrecoverable_frames: usize,
    lost_packets: usize,
    /// The queue left behind the last frame: what a control ping waits behind.
    standing_queue: Duration,
}
/// A deterministic model, not a measurement: a 1 Gbps host feeding a client's
/// 100 Mbps Ethernet port (the Onn 4K Pro's is 10/100) through a tail-drop
/// queue of `queue_bytes`. Ten seconds of 60 fps frames at the encoder's
/// per-frame budget, an 8x keyframe every five seconds, 20% FEC and
/// encryption, packetized and paced as the host sends them.
fn client_port(encoder_kbps: u32, pacing_kbps: i64, queue_bytes: usize) -> ClientPort {
    use crate::network_pacing::{
        Pacer, batch_payload_limit, overhead, rate_bps, video_wire_rate_bps,
    };
    let packetizer = crate::packet::VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: Some([0; 16]),
    };
    let period = Duration::from_secs_f64(1. / 60.);
    let needed = video_wire_rate_bps(&packetizer, encoder_kbps, period, false);
    let bps = rate_bps(pacing_kbps, encoder_kbps, 1_000_000_000, false, needed);
    let datagram = packetizer.packet_size + 16 + 32;
    let per_batch = (batch_payload_limit(bps, datagram, false, 64 * 1024) / datagram).max(1);
    let wire = |bps: f64| Duration::from_secs_f64((datagram + overhead(false)) as f64 * 8. / bps);
    let (host_time, port_time) = (wire(1e9), wire(100e6));
    let capacity = Duration::from_secs_f64(queue_bytes as f64 * 8. / 100e6);
    let start = Instant::now();
    let mut pacer = Pacer::new(start);
    let (mut now, mut drained_at) = (start, start);
    let mut result = ClientPort {
        unrecoverable_frames: 0,
        lost_packets: 0,
        standing_queue: Duration::ZERO,
    };
    for frame in 0..600u32 {
        now = now.max(start + period * frame);
        let payload = (f64::from(encoder_kbps) * 125. * period.as_secs_f64()).ceil() as usize
            * if frame % 300 == 0 { 8 } else { 1 };
        let mut failed = false;
        for (data, fec) in packetizer.block_layout(payload) {
            let (mut lost_data, mut parity) = (0, 0);
            let mut sent = 0;
            while sent < data + fec {
                now = now.max(pacer.due());
                let count = (data + fec - sent).min(per_batch);
                for index in sent..sent + count {
                    now += host_time;
                    let done = drained_at.max(now) + port_time;
                    if done.saturating_duration_since(now) <= capacity {
                        drained_at = done;
                        parity += usize::from(index >= data);
                    } else {
                        result.lost_packets += 1;
                        lost_data += usize::from(index < data);
                    }
                }
                pacer.sent(now, count * datagram, count, false, bps);
                sent += count;
            }
            failed |= lost_data > parity;
        }
        result.unrecoverable_frames += usize::from(failed);
    }
    result.standing_queue = drained_at.saturating_duration_since(now);
    result
}
#[test]
fn warp_requests_at_the_clients_bitrate_fit_a_100_mbps_client_port() {
    // 1 MiB holds about 84 ms at 100 Mbps, near the 78-80 ms round trip an
    // Onn client on Ethernet reported; 16 KiB is a shallow switch queue.
    let deep = 1024 * 1024;
    for warp in [1, 2, 4] {
        let mut stream = artemis_announce(60 * warp);
        apply(&mut stream, 60_000, &Config::default());
        for queue in [deep, 16 * 1024] {
            let capped = client_port(stream.bitrate_kbps, 80_000, queue);
            assert_eq!(capped.lost_packets, 0, "warp {warp}, {queue} B: {capped:?}");
            assert_eq!(capped.unrecoverable_frames, 0);
            assert!(capped.standing_queue < Duration::from_millis(15));
        }
        // The default 800 Mbps bursts need the deep queue, but fit it.
        let default = client_port(stream.bitrate_kbps, 0, deep);
        assert_eq!(default.unrecoverable_frames, 0, "warp {warp}: {default:?}");
    }
    // Negative control, the previous policy: Warp 2 multiplied the 40 Mbps
    // budget by four. About 165 Mbps cannot fit the port: the queue stays
    // full, as an 80 ms round trip on a LAN shows, and nearly every frame dies.
    let previous = 40_000 * 4 * 80 / 100 - 192 - 500;
    let overloaded = client_port(previous, 0, deep);
    assert!(overloaded.unrecoverable_frames > 540, "{overloaded:?}");
    assert!(overloaded.standing_queue > Duration::from_millis(75));
}

struct GridSim {
    steady_fps: f64,
    steady_age_p50_ms: f64,
    steady_age_p99_ms: f64,
    steady_repeats: usize,
    min_slot: Duration,
    max_slot: Duration,
}

fn regular_grid_frames(
    source_fps: f64,
    seconds: f64,
    detect_ms: f64,
    jitter_ms: f64,
    seed: u64,
) -> Vec<(u64, u64)> {
    let interval_ns = 1e9 / source_fps;
    let detect_ns = (detect_ms * 1e6).round() as u64;
    let count = ((seconds + 1.0) * source_fps).ceil() as usize;
    let mut frames: Vec<(u64, u64)> = (0..count)
        .map(|i| {
            let jitter = (noise(i, seed) * 2.0 - 1.0) * jitter_ms * 1e6;
            let captured = (i as f64 * interval_ns + jitter).max(0.0).round() as u64;
            (captured, captured + detect_ns)
        })
        .collect();
    frames.sort_by_key(|&(captured, _)| captured);
    frames
}

fn simulate_grid_frames(
    stream_fps: f64,
    frames_ns: &[(u64, u64)],
    start_phase_ms: f64,
    seconds: f64,
    settle_fraction: f64,
) -> GridSim {
    let start = Instant::now();
    let period = Duration::from_nanos((1e9 / stream_fps).round() as u64);
    let offset = Duration::from_nanos((start_phase_ms * 1e6).round() as u64);
    let mut cadence = Cadence::new(start + offset, period, true);
    let ticks = (seconds * stream_fps).round() as usize;
    let steady_from = (ticks as f64 * settle_fraction).round() as usize;
    let wake_delay = Duration::from_micros(200);
    let encode_lead = Duration::from_micros(100);
    let mut frame_idx = 0usize;
    let mut last_claimed: Option<usize> = None;
    let mut slots = Vec::with_capacity(ticks);
    let mut ages = Vec::new();
    let mut steady_repeats = 0usize;

    for tick in 0..ticks {
        let due = cadence.deadline();
        slots.push(due);
        let wake = due + wake_delay;
        let wake_ns = wake.saturating_duration_since(start).as_nanos() as u64;
        while frame_idx + 1 < frames_ns.len() && frames_ns[frame_idx + 1].1 <= wake_ns {
            frame_idx += 1;
        }
        let (captured_ns, published_ns) = frames_ns[frame_idx];
        let fresh = if published_ns <= wake_ns {
            let is_new = last_claimed != Some(frame_idx);
            last_claimed = Some(frame_idx);
            is_new
        } else {
            false
        };
        let begin = wake + encode_lead;
        if fresh {
            let captured = start + Duration::from_nanos(captured_ns);
            let ready = start + Duration::from_nanos(published_ns);
            if tick >= steady_from {
                ages.push(wake.saturating_duration_since(captured).as_secs_f64() * 1000.);
            }
            cadence.submitted_captured(begin, ready);
        } else {
            if tick >= steady_from {
                steady_repeats += 1;
            }
            cadence.submitted(begin);
        }
    }

    let steady_slots = &slots[steady_from..];
    let first = *steady_slots.first().unwrap();
    let last = *steady_slots.last().unwrap();
    let span = last.duration_since(first).as_secs_f64();
    let steady_fps = (steady_slots.len() - 1) as f64 / span;
    ages.sort_by(f64::total_cmp);
    let steady_age_p50_ms = ages[ages.len() / 2];
    let steady_age_p99_ms = ages[ages.len() * 99 / 100];
    let min_slot = slots
        .windows(2)
        .map(|w| w[1].duration_since(w[0]))
        .min()
        .unwrap();
    let max_slot = slots
        .windows(2)
        .map(|w| w[1].duration_since(w[0]))
        .max()
        .unwrap();
    GridSim {
        steady_fps,
        steady_age_p50_ms,
        steady_age_p99_ms,
        steady_repeats,
        min_slot,
        max_slot,
    }
}

#[test]
fn fixed_grid_phase_aligns_arbitrary_startup_offsets_smoothly_at_60_fps() {
    let period = Duration::from_nanos((1e9 / 60.0_f64).round() as u64);
    let max_step = period / 16;

    // Normal WGC detection delay (0.3 ms) across mid-period, near-end, cliff-zone,
    // and edge-straddling arbitrary startup phases.
    let frames_fast = regular_grid_frames(60.0, 10.0, 0.3, 0.3, 11);
    for start_phase_ms in [9.0, 16.4, 0.2, 0.3] {
        let sim = simulate_grid_frames(60.0, &frames_fast, start_phase_ms, 10.0, 0.25);
        assert!(
            (sim.steady_fps - 60.0).abs() < 0.05,
            "phase {start_phase_ms}: fps {}",
            sim.steady_fps
        );
        assert_eq!(sim.steady_repeats, 0, "phase {start_phase_ms}");
        assert!(
            sim.steady_age_p50_ms < 2.6,
            "phase {start_phase_ms}: p50 {:.2} ms",
            sim.steady_age_p50_ms
        );
        assert!(
            sim.steady_age_p99_ms < 3.0,
            "phase {start_phase_ms}: p99 {:.2} ms",
            sim.steady_age_p99_ms
        );
        assert!(sim.min_slot >= period - max_step, "p={start_phase_ms}");
        assert!(sim.max_slot <= period + max_step, "p={start_phase_ms}");
    }

    // Elevated capture/detection delay (2.0 ms): must adapt its safety floor without
    // falling behind a full period or oscillating across the availability cliff.
    let frames_slow = regular_grid_frames(60.0, 10.0, 2.0, 0.3, 13);
    for start_phase_ms in [9.0, 0.8, 1.8] {
        let sim = simulate_grid_frames(60.0, &frames_slow, start_phase_ms, 10.0, 0.25);
        assert!(
            (sim.steady_fps - 60.0).abs() < 0.05,
            "slow phase {start_phase_ms}: fps {}",
            sim.steady_fps
        );
        assert_eq!(sim.steady_repeats, 0, "slow phase {start_phase_ms}");
        assert!(
            sim.steady_age_p50_ms < 4.5,
            "slow phase {start_phase_ms}: p50 {:.2} ms",
            sim.steady_age_p50_ms
        );
        assert!(
            sim.steady_age_p99_ms < 5.0,
            "slow phase {start_phase_ms}: p99 {:.2} ms",
            sim.steady_age_p99_ms
        );
        assert!(sim.min_slot >= period - max_step);
        assert!(sim.max_slot <= period + max_step);
    }
}

#[test]
fn fixed_grid_phase_aligns_120hz_and_240hz_regular_sources_on_60_fps_grid() {
    for (src_fps, stream_fps, start_phase_ms, detect_ms, jitter_ms, p50_cap) in [
        (120.0, 60.0, 5.0, 0.3, 0.3, 2.0),
        (120.0, 60.0, 0.3, 0.3, 0.3, 2.8),
        (120.0, 60.0, 5.0, 1.3, 0.2, 4.0),
        (120.0, 60.0, 5.0, 1.5, 0.2, 4.0),
        (120.0, 60.0, 5.0, 2.0, 0.3, 4.5),
        (240.0, 60.0, 3.0, 0.3, 0.2, 2.0),
        (240.0, 60.0, 3.0, 1.3, 0.1, 3.8),
        (240.0, 60.0, 3.0, 2.0, 0.2, 4.0),
        (240.0, 120.0, 3.0, 1.1, 0.05, 3.0),
    ] {
        let stream_period = Duration::from_nanos((1e9_f64 / stream_fps).round() as u64);
        let stream_max_step = stream_period / 16;
        let frames = regular_grid_frames(src_fps, 10.0, detect_ms, jitter_ms, 19);
        let sim = simulate_grid_frames(stream_fps, &frames, start_phase_ms, 10.0, 0.25);
        assert!(
            (sim.steady_fps - stream_fps).abs() < 0.05,
            "{src_fps}->{stream_fps} Hz phi={start_phase_ms} d={detect_ms}: fps {}",
            sim.steady_fps
        );
        assert_eq!(
            sim.steady_repeats, 0,
            "{src_fps}->{stream_fps} Hz phi={start_phase_ms} d={detect_ms}"
        );
        assert!(
            sim.steady_age_p50_ms < p50_cap,
            "{src_fps}->{stream_fps} Hz phi={start_phase_ms} d={detect_ms}: p50 {:.2} ms",
            sim.steady_age_p50_ms
        );
        assert!(sim.min_slot >= stream_period - stream_max_step);
        assert!(sim.max_slot <= stream_period + stream_max_step);
    }
}

#[test]
fn fixed_grid_phase_alignment_does_not_drift_rate_on_unlocked_sources() {
    let period = Duration::from_nanos((1e9 / 60.0_f64).round() as u64);

    for src_fps in [47.0, 55.0, 58.0, 59.0, 61.0, 62.0, 65.0, 73.0, 90.0, 144.0] {
        let frames = regular_grid_frames(src_fps, 10.0, 0.3, 0.3, 17);
        let sim = simulate_grid_frames(60.0, &frames, 9.0, 10.0, 0.25);
        assert!(
            (sim.steady_fps - 60.0).abs() < 0.05,
            "unlocked {src_fps} fps drifted grid to {:.3} fps",
            sim.steady_fps
        );
        assert_eq!(sim.min_slot, period, "unlocked {src_fps} fps");
        assert_eq!(sim.max_slot, period, "unlocked {src_fps} fps");
    }

    // Irregular variable frame times (12..24 ms) must keep the exact stream period.
    let mut variable = Vec::new();
    let mut now_ns = 0u64;
    let mut index = 0usize;
    while now_ns < 11_000_000_000 {
        variable.push((now_ns, now_ns + 300_000));
        now_ns += ((12.0 + 12.0 * noise(index, 23)) * 1e6).round() as u64;
        index += 1;
    }
    let sim = simulate_grid_frames(60.0, &variable, 9.0, 10.0, 0.25);
    assert!(
        (sim.steady_fps - 60.0).abs() < 0.05,
        "variable source drifted grid to {:.3} fps",
        sim.steady_fps
    );
    assert_eq!(sim.min_slot, period);
    assert_eq!(sim.max_slot, period);
}

#[test]
fn fixed_grid_static_repeats_preserve_alignment_and_long_pauses_reset_cleanly() {
    // Locked 30 Hz source on a 60 fps grid interleaves fresh frames and static repeats;
    // repeats must not clear the observe window or disturb alignment.
    let frames_30 = regular_grid_frames(30.0, 10.0, 0.3, 0.3, 29);
    let sim_30 = simulate_grid_frames(60.0, &frames_30, 9.0, 10.0, 0.25);
    assert!((sim_30.steady_fps - 60.0).abs() < 0.05);
    assert!(
        sim_30.steady_age_p50_ms < 2.0,
        "30 Hz on 60 fps grid: p50 {:.2} ms",
        sim_30.steady_age_p50_ms
    );

    // A long static pause (repeats via `submitted`) keeps exact `period` spacing and
    // re-aligns cleanly when fresh frames resume at a new phase (+8 ms).
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_667);
    let mut cadence = Cadence::new(start + Duration::from_millis(9), period, true);
    let wake_delay = Duration::from_micros(200);
    let mut source_phase = start;
    for _ in 0..40 {
        let due = cadence.deadline();
        while source_phase + period <= due {
            source_phase += period;
        }
        cadence.submitted_captured(due + wake_delay, source_phase);
    }
    let due = cadence.deadline();
    let initial_age = due.saturating_duration_since(source_phase + period);
    assert!(initial_age < Duration::from_millis(2));

    // 180 static repeats (~3 s): every slot must stay strictly `period` apart.
    for _ in 0..180 {
        let due = cadence.deadline();
        cadence.submitted(due + wake_delay);
        assert_eq!(cadence.deadline().duration_since(due), period);
    }

    // Resume motion shifted +8 ms relative to the static grid; cadence must re-align.
    let resume_due = cadence.deadline();
    let mut shifted_source = resume_due - Duration::from_millis(8);
    for _ in 0..40 {
        let due = cadence.deadline();
        while shifted_source + period <= due {
            shifted_source += period;
        }
        cadence.submitted_captured(due + wake_delay, shifted_source);
    }
    let due = cadence.deadline();
    let settled_age = due.saturating_duration_since(shifted_source + period);
    assert!(
        settled_age < Duration::from_millis(2),
        "expected re-alignment after static pause, got {settled_age:?}"
    );
}

#[test]
fn fixed_grid_phase_lock_overrides_alignment_and_resets_cleanly_on_release() {
    let start = Instant::now();
    let period = Duration::from_nanos(16_666_667);
    let client_period = Duration::from_nanos(16_661_000);
    let wake_delay = Duration::from_micros(200);
    let mut cadence = Cadence::new(start + Duration::from_millis(9), period, true);
    let mut source = start;

    // Converge Fixed Grid phase first.
    for _ in 0..40 {
        let due = cadence.deadline();
        while source + period <= due {
            source += period;
        }
        cadence.submitted_captured(due + wake_delay, source);
    }

    // Phase Lock takes over: every single interval must match `client_period` exactly.
    for _ in 0..200 {
        let due = cadence.deadline();
        cadence.submitted_after(due + wake_delay, client_period);
        assert_eq!(cadence.deadline().duration_since(due), client_period);
    }

    // Release Phase Lock with a shifted source (+7 ms): Fixed Grid must re-settle cleanly.
    let mut released_source = cadence.deadline() - Duration::from_millis(7);
    for _ in 0..40 {
        let due = cadence.deadline();
        while released_source + period <= due {
            released_source += period;
        }
        cadence.submitted_captured(due + wake_delay, released_source);
    }
    let due = cadence.deadline();
    let settled_age = due.saturating_duration_since(released_source + period);
    assert!(
        settled_age < Duration::from_millis(2),
        "expected re-alignment after Phase Lock release, got {settled_age:?}"
    );
}

#[test]
fn fixed_grid_phase_alignment_scales_to_high_refresh_rates() {
    for (hz, start_phase_ms, detect_ms, jitter_ms, p50_cap) in [
        (120.0, 4.5, 0.3, 0.2, 1.6),
        (144.0, 3.5, 0.2, 0.2, 1.4),
        (240.0, 2.2, 0.2, 0.15, 1.0),
        (360.0, 1.4, 0.15, 0.1, 0.8),
    ] {
        let period = Duration::from_nanos((1e9_f64 / hz).round() as u64);
        let max_step = period / 16;
        let frames = regular_grid_frames(hz, 6.0, detect_ms, jitter_ms, 31);
        let sim = simulate_grid_frames(hz, &frames, start_phase_ms, 6.0, 0.25);
        assert!(
            (sim.steady_fps - hz).abs() < 0.1,
            "{hz} Hz: fps {:.2}",
            sim.steady_fps
        );
        assert_eq!(sim.steady_repeats, 0, "{hz} Hz");
        assert!(
            sim.steady_age_p50_ms < p50_cap,
            "{hz} Hz: p50 {:.2} ms",
            sim.steady_age_p50_ms
        );
        assert!(sim.min_slot >= period - max_step, "{hz} Hz");
        assert!(sim.max_slot <= period + max_step, "{hz} Hz");
    }
}

#[test]
fn fixed_grid_unsmooth_and_out_of_window_captures_do_not_corrupt_cadence() {
    let start = Instant::now();
    let period = Duration::from_millis(16);

    // Unsmoothed cadence always anchors to `now + period`.
    let mut unsmooth = Cadence::new(start, period, false);
    let now = start + Duration::from_micros(300);
    unsmooth.submitted_captured(now, start);
    assert_eq!(unsmooth.deadline(), now + period);

    // Normal late misses (`0 < ready - due < period / 2`) slew `due` later
    // immediately (bounded by `period / 16`) instead of getting trapped in
    // unpaced dispatch; genuine multi-frame stalls (`ready - due >= period / 2`)
    // and stale captures (`due - ready >= 1.5 * period`) keep exact `period`.
    let mut cadence = Cadence::new(start + Duration::from_millis(40), period, true);
    let due0 = cadence.deadline();
    let late_now = due0 + Duration::from_millis(5);
    let late_ready = due0 + Duration::from_millis(4);
    cadence.submitted_captured(late_now, late_ready);
    assert_eq!(cadence.deadline(), due0 + period + period / 16);

    let due_stall = cadence.deadline();
    let stall_now = due_stall + Duration::from_millis(10);
    let stall_ready = due_stall + Duration::from_millis(9);
    cadence.submitted_captured(stall_now, stall_ready);
    assert_eq!(cadence.deadline(), due_stall + period);

    let due1 = cadence.deadline();
    let stale_now = due1 + Duration::from_micros(200);
    let stale_cap = due1 - Duration::from_millis(30);
    cadence.submitted_captured(stale_now, stale_cap);
    assert_eq!(cadence.deadline(), due1 + period);

    // Gentle fractional refresh (59.94 Hz on 60.00 Hz grid) stays locked with zero repeats.
    let ntsc = regular_grid_frames(59.94, 20.0, 0.3, 0.3, 41);
    let sim = simulate_grid_frames(60.0, &ntsc, 9.0, 20.0, 0.2);
    assert_eq!(sim.steady_repeats, 0);
    assert!(
        sim.steady_age_p50_ms < 2.0,
        "59.94 Hz: p50 {:.2} ms",
        sim.steady_age_p50_ms
    );
}

#[test]
fn share_breakdown_uses_negotiated_audio_kbps_for_pcm_dolby_and_hq_opus() {
    use rubylight_protocol::audio_ext::{CODEC_AC3, CODEC_EAC3, CODEC_OPUS, CODEC_PCM};

    let wire_kbps = 100_000u32;
    let cases = [
        (
            "5.1 24-bit 96 kHz PCM",
            CODEC_PCM,
            6u8,
            false,
            96_000u32,
            24u8,
        ),
        ("AC-3 5.1", CODEC_AC3, 6, false, 0, 0),
        ("E-AC-3", CODEC_EAC3, 6, false, 0, 0),
        ("7.1.4 HQ Opus", CODEC_OPUS, 12, true, 0, 0),
    ];
    for (label, codec, channels, quality, pcm_hz, pcm_bits) in cases {
        let mut stream = artemis_announce(60);
        stream.configured_bitrate_kbps = wire_kbps;
        stream.audio_codec = codec;
        stream.audio_channels = channels;
        stream.audio_quality = quality;
        stream.audio_pcm_rate_hz = pcm_hz;
        stream.audio_pcm_bits = pcm_bits;

        let expected_audio = crate::audio_passthrough::negotiated_audio_kbps(&stream);
        apply(&mut stream, wire_kbps, &Config::default());
        let explained = explain_bitrate(&stream, &Config::default(), wire_kbps);
        assert_eq!(
            explained.audio_reserved_kbps, expected_audio,
            "{label}: explain_bitrate audio_reserved_kbps mismatch"
        );

        let mut pw = artemis_announce(60);
        pw.configured_bitrate_kbps = wire_kbps;
        pw.codec = 3;
        pw.audio_codec = codec;
        pw.audio_channels = channels;
        pw.audio_quality = quality;
        pw.audio_pcm_rate_hz = pcm_hz;
        pw.audio_pcm_bits = pcm_bits;
        let pw_explained = explain_bitrate(&pw, &Config::default(), wire_kbps);
        assert_eq!(
            pw_explained.audio_reserved_kbps,
            (expected_audio * 3).div_ceil(2),
            "{label} (PyroWave 1.5x): audio_reserved_kbps mismatch"
        );
    }
}

#[test]
fn fixed_grid_repeat_grace_eliminates_59_997_fps_idd_push_slot_stealing() {
    // Reproduces Issue #144 (7.9.7 regression after commit d845433f8d):
    // A 59.997 FPS game (`16.6675 ms` nominal) pushed via `idd-push` with render + publish
    // jitter on a 60.000 Hz Fixed Grid (`limit_static_rate = false`). Without bounded repeat
    // grace, a frame arriving 0.1–2.0 ms past `cadence.deadline()` loses its slot to an
    // immediate static repeat and is held ~16 ms or superseded by the next capture.
    const STREAM_PERIOD_NS: u64 = 16_666_667;
    const SOURCE_PERIOD_NS: u64 = 16_667_500; // 59.997 FPS
    const FRAMES: usize = 1_500; // 25 s
    const WARMUP: usize = 120;

    struct ResultMetrics {
        repeats: usize,
        skipped: usize,
        steady_fps: f64,
        slot_min_ns: u64,
        slot_max_ns: u64,
        interval_p95_err_ns: u64,
    }

    let make_idd_frames = |seed: u64| -> Vec<(u64, u64)> {
        let mut out = Vec::with_capacity(FRAMES);
        let mut prev_pub = 0u64;
        for i in 0..FRAMES {
            // Render/RTSS wobble in [-1.1 ms, +1.1 ms] plus IDD-push publish delay 0.2..1.4 ms.
            let wobble = ((noise(i, seed) - 0.5) * 2_200_000.0).round() as i64;
            let captured = ((i as i64) * (SOURCE_PERIOD_NS as i64) + wobble).max(0) as u64;
            let push_delay = (200_000.0 + noise(i, seed + 1) * 1_200_000.0).round() as u64;
            let published = (captured + push_delay).max(prev_pub + 1_000);
            prev_pub = published;
            out.push((captured, published));
        }
        out
    };

    let simulate = |frames: &[(u64, u64)],
                    start_offset_ns: u64,
                    phase_lock_period: Option<Duration>,
                    with_grace: bool|
     -> ResultMetrics {
        let origin = Instant::now();
        let period = Duration::from_nanos(STREAM_PERIOD_NS);
        let wake_delay = Duration::from_micros(150);
        let mut cadence =
            Cadence::new(origin + Duration::from_nanos(start_offset_ns), period, true);
        let mut freshness = crate::capture_policy::Freshness::default();
        let mut pub_idx = 0usize;
        let mut last_claimed: Option<usize> = None;
        let mut repeats = 0usize;
        let mut skipped = 0usize;
        let mut steady_slots = Vec::new();
        let mut steady_submits = Vec::new();

        for tick in 0..(FRAMES - 20) {
            let due = cadence.deadline();
            let mut now = due + wake_delay;
            let advance_captures =
                |up_to: Instant,
                 pub_idx: &mut usize,
                 freshness: &mut crate::capture_policy::Freshness| {
                    let up_to_ns = up_to.saturating_duration_since(origin).as_nanos() as u64;
                    while *pub_idx < frames.len() && frames[*pub_idx].1 <= up_to_ns {
                        let (cap, pub_at) = frames[*pub_idx];
                        freshness.observe_capture(cap, pub_at.saturating_sub(cap), None, true);
                        *pub_idx += 1;
                    }
                };
            advance_captures(now, &mut pub_idx, &mut freshness);
            if pub_idx == 0 {
                cadence.submitted(now);
                continue;
            }
            let mut cur_idx = pub_idx - 1;
            let mut fresh = last_claimed != Some(cur_idx);

            if !fresh && with_grace {
                let presented = origin + Duration::from_nanos(frames[cur_idx].0);
                let source_interval = freshness
                    .picture_interval()
                    .or_else(|| freshness.median_interval())
                    .map(Duration::from_nanos);
                let grace_cap = cadence.repeat_deadline(presented, source_interval);
                if now < grace_cap {
                    // Simulate `Latest::wait_if_current_or`: wake the microsecond the next
                    // capture publishes if it arrives before `grace_cap`, otherwise time out.
                    let next_pub = frames
                        .get(pub_idx)
                        .map(|&(_, p)| origin + Duration::from_nanos(p));
                    if let Some(arrived) = next_pub.filter(|&t| t <= grace_cap) {
                        now = arrived;
                        advance_captures(now, &mut pub_idx, &mut freshness);
                        cur_idx = pub_idx - 1;
                        fresh = last_claimed != Some(cur_idx);
                    } else {
                        now = grace_cap;
                    }
                }
            }

            if tick >= WARMUP {
                steady_slots.push(due);
                steady_submits.push(now);
                if fresh {
                    if let Some(prev) = last_claimed {
                        skipped += cur_idx.saturating_sub(prev + 1);
                    }
                } else {
                    repeats += 1;
                }
            }
            last_claimed = Some(cur_idx);

            match phase_lock_period {
                Some(client_period) => cadence.submitted_after(now, client_period),
                None if fresh => {
                    let ready = origin + Duration::from_nanos(frames[cur_idx].1);
                    cadence.submitted_captured(now, ready);
                }
                None => cadence.submitted(now),
            }
        }

        let span = steady_slots
            .last()
            .unwrap()
            .duration_since(*steady_slots.first().unwrap())
            .as_secs_f64();
        let steady_fps = (steady_slots.len() - 1) as f64 / span;
        let slot_min_ns = steady_slots
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
            .min()
            .unwrap();
        let slot_max_ns = steady_slots
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
            .max()
            .unwrap();
        let mut interval_errs: Vec<u64> = steady_submits
            .windows(2)
            .map(|w| {
                let dt = w[1].duration_since(w[0]).as_nanos() as u64;
                dt.abs_diff(STREAM_PERIOD_NS)
            })
            .collect();
        interval_errs.sort_unstable();
        let interval_p95_err_ns = interval_errs[interval_errs.len() * 95 / 100];

        ResultMetrics {
            repeats,
            skipped,
            steady_fps,
            slot_min_ns,
            slot_max_ns,
            interval_p95_err_ns,
        }
    };

    let frames = make_idd_frames(144);
    let max_step_ns = STREAM_PERIOD_NS / 16;

    // Phase Lock OFF: starting right on the cliff (`0.9 ms` offset) where jitter lands both
    // sides of the deadline; grace catches late arrivals so GridPhase aligns cleanly with
    // dramatically fewer repeats & skipped frames and tight interval regularity.
    for start_offset_ns in [500_000_u64, 900_000, 8_000_000] {
        let without = simulate(&frames, start_offset_ns, None, false);
        let with = simulate(&frames, start_offset_ns, None, true);
        assert!(
            with.repeats <= without.repeats && with.repeats <= 2,
            "PL off offset={start_offset_ns}: with={} repeats vs without={} repeats",
            with.repeats,
            without.repeats
        );
        assert!(
            with.skipped <= without.skipped && with.skipped <= 2,
            "PL off offset={start_offset_ns}: with={} skipped vs without={} skipped",
            with.skipped,
            without.skipped
        );
        assert!(
            (with.steady_fps - 60.0).abs() < 0.05,
            "PL off offset={start_offset_ns}: fps {:.3}",
            with.steady_fps
        );
        assert!(
            with.slot_min_ns >= STREAM_PERIOD_NS - max_step_ns
                && with.slot_max_ns <= STREAM_PERIOD_NS + max_step_ns,
            "PL off offset={start_offset_ns}: slot range {}..{}",
            with.slot_min_ns,
            with.slot_max_ns
        );
        assert!(
            with.interval_p95_err_ns < 2_500_000,
            "PL off offset={start_offset_ns}: p95 interval err {} us",
            with.interval_p95_err_ns / 1_000
        );
    }

    // Phase Lock ON (60.000 Hz fixed client latch): starting right in the cliff zone (`700 us`
    // offset) where 59.997 FPS + jitter crosses the fixed deadline. Without grace, slot
    // stealing triggers dozens of repeat+skip pairs; with grace anchored to the original Grid
    // deadline, repeats and skips drop sharply while the Grid phase stays locked to exact
    // `STREAM_PERIOD_NS` slots.
    let pl_period = Duration::from_nanos(STREAM_PERIOD_NS);
    let without_pl = simulate(&frames, 700_000, Some(pl_period), false);
    let with_pl = simulate(&frames, 700_000, Some(pl_period), true);
    assert!(
        without_pl.repeats > 50 && without_pl.skipped > 50,
        "expected cliff-zone thrashing without grace: repeats={} skipped={}",
        without_pl.repeats,
        without_pl.skipped
    );
    assert!(
        with_pl.repeats <= 2 && with_pl.skipped <= 2,
        "PL on with grace should eliminate cliff thrashing: with=(repeats={}, skipped={}) vs without=(repeats={}, skipped={})",
        with_pl.repeats,
        with_pl.skipped,
        without_pl.repeats,
        without_pl.skipped
    );
    assert_eq!(with_pl.slot_min_ns, STREAM_PERIOD_NS);
    assert_eq!(with_pl.slot_max_ns, STREAM_PERIOD_NS);
    assert!((with_pl.steady_fps - 60.0).abs() < 0.02);
    assert!(
        with_pl.interval_p95_err_ns < 2_500_000,
        "PL on p95 interval err {} us",
        with_pl.interval_p95_err_ns / 1_000
    );
}

#[test]
fn fixed_grid_phase_lock_stands_aside_for_59_997_fps_capped_source_and_aligns_cleanly() {
    use crate::capture_policy::Freshness;
    use crate::phase_sync::PhaseSync;
    use rubylight_protocol::phase_lock::{PhaseLock, Report, SlackWindow};

    const STREAM_PERIOD_NS: u64 = 16_666_667; // 60.000 Hz Fixed Grid
    const CLIENT_PERIOD_NS: u64 = 16_661_111; // 60.020 Hz client refresh (drifts ~0.39 ms/s)
    const SOURCE_PERIOD_NS: u64 = 16_667_500; // 59.997 FPS RTSS cap
    const FRAMES: usize = 1_500; // 25 s
    const WARMUP: usize = 150;

    let mut frames = Vec::with_capacity(FRAMES);
    let mut prev_pub = 0u64;
    for i in 0..FRAMES {
        let wobble = ((noise(i, 314) - 0.5) * 2_200_000.0).round() as i64;
        let captured = ((i as i64) * (SOURCE_PERIOD_NS as i64) + wobble).max(0) as u64;
        let push_delay = (200_000.0 + noise(i, 315) * 1_200_000.0).round() as u64;
        let published = (captured + push_delay).max(prev_pub + 1_000);
        prev_pub = published;
        frames.push((captured, published));
    }

    struct SimOut {
        stood_aside: bool,
        steady_repeats: usize,
        steady_skipped: usize,
        steady_fps: f64,
        steady_age_p50_ms: f64,
        steady_age_p95_ms: f64,
        all_min_slot_ns: u64,
        all_max_slot_ns: u64,
    }

    let run = |start_offset_ns: u64, source_aware: bool| -> SimOut {
        let origin = Instant::now();
        let period = Duration::from_nanos(STREAM_PERIOD_NS);
        let wake_delay = Duration::from_micros(150);
        let encode_net_ns = 4_000_000i64;
        let client_phase_ns = 3_000_000i64;

        let mut cadence =
            Cadence::new(origin + Duration::from_nanos(start_offset_ns), period, true);
        let mut pacer = Pacer::new(origin, period);
        let mut freshness = Freshness::default();
        let mut sync = PhaseSync::default();
        let mut window = SlackWindow::default();
        let mut phase_locked = true;
        let mut grid_period = period;

        // Start with Phase Lock already locked (as if arriving from a static desktop).
        sync.on_payload(
            origin,
            &Report {
                frames: 30,
                period_ns: CLIENT_PERIOD_NS as u32,
                lead_ns: PhaseLock::DEFAULT_MARGIN_NS as i32,
                spread_ns: 200_000,
            }
            .encode(),
        );
        pacer.observe_grid_slot(cadence.deadline(), grid_period);

        let mut pub_idx = 0usize;
        let mut last_claimed: Option<usize> = None;
        let mut last_report_ns = 0u64;
        let mut all_slots = Vec::with_capacity(FRAMES);
        let mut steady_slots = Vec::new();
        let mut steady_ages = Vec::new();
        let mut steady_repeats = 0usize;
        let mut steady_skipped = 0usize;
        let mut stood_aside = false;

        let advance_captures = |up_to: Instant, pub_idx: &mut usize, freshness: &mut Freshness| {
            let up_to_ns = up_to.saturating_duration_since(origin).as_nanos() as u64;
            while *pub_idx < frames.len() && frames[*pub_idx].1 <= up_to_ns {
                let (cap, pub_at) = frames[*pub_idx];
                freshness.observe_capture(cap, pub_at.saturating_sub(cap), None, true);
                *pub_idx += 1;
            }
        };

        for tick in 0..(FRAMES - 20) {
            let due = cadence.deadline();
            all_slots.push(due);
            let mut now = due + wake_delay;
            advance_captures(now, &mut pub_idx, &mut freshness);
            if pub_idx == 0 {
                cadence.submitted(now);
                pacer.observe_grid_slot(cadence.deadline(), grid_period);
                continue;
            }
            let mut cur_idx = pub_idx - 1;
            let mut fresh = last_claimed != Some(cur_idx);

            if !fresh {
                let presented = origin + Duration::from_nanos(frames[cur_idx].0);
                let interval = freshness
                    .picture_interval()
                    .or_else(|| freshness.median_interval())
                    .map(Duration::from_nanos);
                if let Some(grace_cap) = pacer.grid_repeat_deadline(presented, interval)
                    && now < grace_cap
                {
                    let next_pub = frames
                        .get(pub_idx)
                        .map(|&(_, p)| origin + Duration::from_nanos(p));
                    if let Some(arrived) = next_pub.filter(|&t| t <= grace_cap) {
                        now = arrived;
                        advance_captures(now, &mut pub_idx, &mut freshness);
                        cur_idx = pub_idx - 1;
                        fresh = last_claimed != Some(cur_idx);
                    } else {
                        now = grace_cap;
                    }
                }
            }

            if tick >= WARMUP {
                steady_slots.push(due);
                if fresh {
                    if let Some(prev) = last_claimed {
                        steady_skipped += cur_idx.saturating_sub(prev + 1);
                    }
                    let cap_at = origin + Duration::from_nanos(frames[cur_idx].0);
                    steady_ages.push(now.saturating_duration_since(cap_at).as_secs_f64() * 1000.0);
                } else {
                    steady_repeats += 1;
                }
            }
            last_claimed = Some(cur_idx);

            // Simulate client receiving the encoded frame and sending 0x5530 reports every 500 ms.
            let ready_at_client_ns =
                now.saturating_duration_since(origin).as_nanos() as i64 + encode_net_ns;
            let slack = (CLIENT_PERIOD_NS as i64
                - (ready_at_client_ns - client_phase_ns).rem_euclid(CLIENT_PERIOD_NS as i64))
            .rem_euclid(CLIENT_PERIOD_NS as i64);
            window.push(slack, CLIENT_PERIOD_NS as i64);
            let now_ns = now.saturating_duration_since(origin).as_nanos() as u64;
            if now_ns.saturating_sub(last_report_ns) >= 500_000_000
                && let Some(rep) = window.report_over(10, (now_ns - last_report_ns) as i64)
            {
                sync.on_payload(now, &rep.encode());
                last_report_ns = now_ns;
            }

            // Mirror `admission.rs::advance_pacing` for Fixed Grid.
            if source_aware {
                if fresh {
                    let (pic, mean) = PhaseSync::grid_source_cadence(
                        freshness.picture_interval().map(Duration::from_nanos),
                        freshness.picture_mean_interval().map(Duration::from_nanos),
                        freshness.median_interval().map(Duration::from_nanos),
                        freshness.mean_interval().map(Duration::from_nanos),
                    );
                    sync.set_grid_source(pic, mean, period);
                }
            } else {
                sync.set_source(None, None, period);
            }
            stood_aside |= sync.standing_aside();

            match sync.interval(now, period) {
                Some(interval) => {
                    cadence.submitted_after(now, interval);
                    phase_locked = true;
                    grid_period = interval;
                }
                None => {
                    if fresh {
                        let ready = origin + Duration::from_nanos(frames[cur_idx].1);
                        cadence.submitted_captured(now, ready);
                    } else {
                        cadence.submitted(now);
                    }
                    if std::mem::take(&mut phase_locked) {
                        grid_period = period;
                    }
                }
            }
            pacer.observe_grid_slot(cadence.deadline(), grid_period);
        }

        steady_ages.sort_by(f64::total_cmp);
        let span = steady_slots
            .last()
            .unwrap()
            .duration_since(*steady_slots.first().unwrap())
            .as_secs_f64();
        let steady_fps = (steady_slots.len() - 1) as f64 / span;
        let all_min_slot_ns = all_slots
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
            .min()
            .unwrap();
        let all_max_slot_ns = all_slots
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
            .max()
            .unwrap();

        SimOut {
            stood_aside,
            steady_repeats,
            steady_skipped,
            steady_fps,
            steady_age_p50_ms: steady_ages[steady_ages.len() / 2],
            steady_age_p95_ms: steady_ages[steady_ages.len() * 95 / 100],
            all_min_slot_ns,
            all_max_slot_ns,
        }
    };

    let max_step_ns = STREAM_PERIOD_NS / 16;
    for start_offset_ns in [500_000u64, 900_000, 8_000_000, 15_000_000] {
        let aware = run(start_offset_ns, true);
        assert!(aware.stood_aside, "offset={start_offset_ns}");
        assert!(
            aware.steady_repeats <= 1 && aware.steady_skipped <= 1,
            "offset={start_offset_ns}: repeats={} skipped={}",
            aware.steady_repeats,
            aware.steady_skipped
        );
        assert!(
            (aware.steady_fps - 60.0).abs() < 0.05,
            "offset={start_offset_ns}: steady_fps={:.3}",
            aware.steady_fps
        );
        assert!(
            aware.steady_age_p50_ms < 3.5,
            "offset={start_offset_ns}: p50 age {:.2} ms",
            aware.steady_age_p50_ms
        );
        assert!(
            aware.all_min_slot_ns >= STREAM_PERIOD_NS - max_step_ns
                && aware.all_max_slot_ns <= STREAM_PERIOD_NS + max_step_ns,
            "offset={start_offset_ns}: transition burst/drop slot range {}..{} ns",
            aware.all_min_slot_ns,
            aware.all_max_slot_ns
        );
    }

    // Negative control: blind Phase Lock (`set_source(None, None, period)`) never stands aside
    // and steers the Grid slot across the 59.997 FPS game's cadence as the 60.02 Hz client
    // drifts, inflating host-side capture age well past aligned steady state.
    let blind = run(8_000_000, false);
    assert!(!blind.stood_aside);
    assert!(
        blind.steady_age_p95_ms > 10.0,
        "expected blind Phase Lock to drift frame age high, got p95={:.2} ms",
        blind.steady_age_p95_ms
    );
}

#[test]
fn fixed_grid_phase_lock_stays_locked_and_steers_smoothly_on_120_and_180_fps_sources() {
    use crate::capture_policy::Freshness;
    use crate::phase_sync::PhaseSync;
    use rubylight_protocol::phase_lock::{PhaseLock, SlackWindow};

    const STREAM_PERIOD_NS: u64 = 16_666_667; // 60.000 Hz Fixed Grid
    const CLIENT_PERIOD_NS: u64 = 16_661_111; // 60.020 Hz client refresh
    const TICKS: usize = 900; // 15 s
    const STEADY_FROM: usize = 300; // after 5 s lock-in

    for source_fps in [120.0_f64, 144.0, 180.0] {
        let frames = regular_grid_frames(source_fps, 16.0, 0.3, 0.15, 77);
        let origin = Instant::now();
        let period = Duration::from_nanos(STREAM_PERIOD_NS);
        let wake_delay = Duration::from_micros(150);
        let encode_net_ns = 3_500_000i64;
        let client_phase_ns = 9_000_000i64;

        let mut cadence = Cadence::new(origin + Duration::from_millis(5), period, true);
        let mut freshness = Freshness::default();
        let mut sync = PhaseSync::default();
        let mut window = SlackWindow::default();
        let mut pub_idx = 0usize;
        let mut last_claimed: Option<usize> = None;
        let mut last_report_ns = 0u64;
        let mut aside_ticks = 0usize;
        let mut locked_steady_ticks = 0usize;
        let mut steady_slots = Vec::new();
        let mut steady_slacks = Vec::new();

        for tick in 0..TICKS {
            let due = cadence.deadline();
            let now = due + wake_delay;
            let now_ns = now.saturating_duration_since(origin).as_nanos() as u64;
            while pub_idx < frames.len() && frames[pub_idx].1 <= now_ns {
                let (cap, pub_at) = frames[pub_idx];
                freshness.observe_capture(cap, pub_at.saturating_sub(cap), None, true);
                pub_idx += 1;
            }
            if pub_idx == 0 {
                cadence.submitted(now);
                continue;
            }
            let cur_idx = pub_idx - 1;
            let fresh = last_claimed != Some(cur_idx);
            last_claimed = Some(cur_idx);

            let ready_at_client_ns = now_ns as i64 + encode_net_ns;
            let slack = (CLIENT_PERIOD_NS as i64
                - (ready_at_client_ns - client_phase_ns).rem_euclid(CLIENT_PERIOD_NS as i64))
            .rem_euclid(CLIENT_PERIOD_NS as i64);
            window.push(slack, CLIENT_PERIOD_NS as i64);
            if tick >= STEADY_FROM {
                steady_slots.push(due);
                steady_slacks.push(slack);
            }
            if now_ns.saturating_sub(last_report_ns) >= 500_000_000
                && let Some(rep) = window.report_over(10, (now_ns - last_report_ns) as i64)
            {
                sync.on_payload(now, &rep.encode());
                last_report_ns = now_ns;
            }

            if fresh {
                let (pic, mean) = PhaseSync::grid_source_cadence(
                    freshness.picture_interval().map(Duration::from_nanos),
                    freshness.picture_mean_interval().map(Duration::from_nanos),
                    freshness.median_interval().map(Duration::from_nanos),
                    freshness.mean_interval().map(Duration::from_nanos),
                );
                sync.set_grid_source(pic, mean, period);
            }
            assert_eq!(
                sync.step_interval(),
                None,
                "{source_fps} fps on Fixed Grid must stay in continuous mode"
            );
            if sync.standing_aside() {
                aside_ticks += 1;
            }
            match sync.interval(now, period) {
                Some(interval) => {
                    if tick >= STEADY_FROM {
                        locked_steady_ticks += 1;
                    }
                    cadence.submitted_after(now, interval);
                }
                None => {
                    if fresh {
                        let ready = origin + Duration::from_nanos(frames[cur_idx].1);
                        cadence.submitted_captured(now, ready);
                    } else {
                        cadence.submitted(now);
                    }
                }
            }
        }

        assert_eq!(
            aside_ticks, 0,
            "{source_fps} fps must never trigger stand-aside"
        );
        assert_eq!(
            locked_steady_ticks,
            TICKS - STEADY_FROM,
            "{source_fps} fps must stay locked through steady state"
        );
        let span = steady_slots
            .last()
            .unwrap()
            .duration_since(*steady_slots.first().unwrap())
            .as_secs_f64();
        let steady_fps = (steady_slots.len() - 1) as f64 / span;
        assert!(
            (steady_fps - 60.02).abs() < 0.015,
            "{source_fps} fps must track client 60.02 Hz refresh, got {steady_fps:.4} fps"
        );
        let min_slot_ns = steady_slots
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
            .min()
            .unwrap();
        let max_slot_ns = steady_slots
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
            .max()
            .unwrap();
        assert!(
            min_slot_ns >= CLIENT_PERIOD_NS - 260_000 && max_slot_ns <= CLIENT_PERIOD_NS + 260_000,
            "{source_fps} fps had non-continuous slot jump: {min_slot_ns}..{max_slot_ns} ns"
        );
        steady_slacks.sort_unstable();
        let p50_slack = steady_slacks[steady_slacks.len() / 2];
        assert!(
            (800_000..=3_200_000).contains(&p50_slack),
            "{source_fps} fps client slack failed to converge near {} ns: p50={p50_slack} ns",
            PhaseLock::DEFAULT_MARGIN_NS
        );
    }
}

#[test]
fn fixed_grid_phase_lock_transitions_uncapped_capped_static_uncapped_without_flapping() {
    use crate::capture_policy::Freshness;
    use crate::phase_sync::PhaseSync;
    use rubylight_protocol::phase_lock::SlackWindow;

    const STREAM_PERIOD_NS: u64 = 16_666_667; // 60.000 Hz Fixed Grid
    const CLIENT_PERIOD_NS: u64 = 16_661_111; // 60.020 Hz client refresh
    const SOURCE_59_997_NS: u64 = 16_667_500;
    const SOURCE_180_NS: u64 = 5_555_556;

    // Build a 24-second capture timeline:
    //   0..4 s:  180 fps uncapped (locked)
    //   4..10 s: 59.997 fps capped (stands aside after SOURCE_FRAMES)
    //  10..14 s: static pause menu with 1 Hz blinking cursor (holds stand-aside, zero flapping)
    //  14..20 s: 180 fps uncapped (exits stand-aside after LEAVE_RATE_FRAMES, relocks cleanly)
    //  20..24 s: static desktop with 1 Hz blinking cursor (holds locked, zero flapping)
    let mut frames: Vec<(u64, u64)> = Vec::new();
    let mut t_ns = 0u64;
    let push_segment = |frames: &mut Vec<(u64, u64)>, start: u64, end: u64, step: u64| {
        let mut t = start;
        while t < end {
            frames.push((t, t + 300_000));
            t += step;
        }
        t
    };
    t_ns = push_segment(&mut frames, t_ns, 4_000_000_000, SOURCE_180_NS);
    t_ns = push_segment(&mut frames, t_ns, 10_000_000_000, SOURCE_59_997_NS);
    // 1 Hz blinking cursor during static pause menu (>500 ms gaps clear Freshness to None).
    t_ns = push_segment(
        &mut frames,
        t_ns.max(10_800_000_000),
        14_000_000_000,
        1_000_000_000,
    );
    t_ns = push_segment(
        &mut frames,
        t_ns.max(14_000_000_000),
        20_000_000_000,
        SOURCE_180_NS,
    );
    let _ = push_segment(
        &mut frames,
        t_ns.max(20_800_000_000),
        24_500_000_000,
        1_000_000_000,
    );

    let origin = Instant::now();
    let period = Duration::from_nanos(STREAM_PERIOD_NS);
    let wake_delay = Duration::from_micros(150);
    let encode_net_ns = 3_500_000i64;
    let client_phase_ns = 6_000_000i64;

    let mut cadence = Cadence::new(origin + Duration::from_millis(2), period, true);
    let mut pacer = Pacer::new(origin, period);
    let mut freshness = Freshness::default();
    let mut sync = PhaseSync::default();
    let mut window = SlackWindow::default();
    let mut phase_locked = false;
    let mut grid_period = period;
    let mut pub_idx = 0usize;
    let mut last_claimed: Option<usize> = None;
    let mut last_report_ns = 0u64;
    let mut all_slots = Vec::new();
    let mut transitions: Vec<(u64, bool)> = Vec::new();
    let mut seg1_locked = 0usize;
    let mut seg3_aside = 0usize;
    let mut seg4_relocked = 0usize;
    let mut seg5_locked = 0usize;

    pacer.observe_grid_slot(cadence.deadline(), grid_period);

    let advance_captures = |up_to: Instant, pub_idx: &mut usize, freshness: &mut Freshness| {
        let up_to_ns = up_to.saturating_duration_since(origin).as_nanos() as u64;
        while *pub_idx < frames.len() && frames[*pub_idx].1 <= up_to_ns {
            let (cap, pub_at) = frames[*pub_idx];
            freshness.observe_capture(cap, pub_at.saturating_sub(cap), None, true);
            *pub_idx += 1;
        }
    };

    for _ in 0..1_440 {
        let due = cadence.deadline();
        all_slots.push(due);
        let mut now = due + wake_delay;
        advance_captures(now, &mut pub_idx, &mut freshness);
        if pub_idx == 0 {
            cadence.submitted(now);
            pacer.observe_grid_slot(cadence.deadline(), grid_period);
            continue;
        }
        let mut cur_idx = pub_idx - 1;
        let mut fresh = last_claimed != Some(cur_idx);

        if !fresh {
            let presented = origin + Duration::from_nanos(frames[cur_idx].0);
            let interval = freshness
                .picture_interval()
                .or_else(|| freshness.median_interval())
                .map(Duration::from_nanos);
            if let Some(grace_cap) = pacer.grid_repeat_deadline(presented, interval)
                && now < grace_cap
            {
                let next_pub = frames
                    .get(pub_idx)
                    .map(|&(_, p)| origin + Duration::from_nanos(p));
                if let Some(arrived) = next_pub.filter(|&t| t <= grace_cap) {
                    now = arrived;
                    advance_captures(now, &mut pub_idx, &mut freshness);
                    cur_idx = pub_idx - 1;
                    fresh = last_claimed != Some(cur_idx);
                } else {
                    now = grace_cap;
                }
            }
        }
        last_claimed = Some(cur_idx);

        let now_ns = now.saturating_duration_since(origin).as_nanos() as u64;
        let ready_at_client_ns = now_ns as i64 + encode_net_ns;
        let slack = (CLIENT_PERIOD_NS as i64
            - (ready_at_client_ns - client_phase_ns).rem_euclid(CLIENT_PERIOD_NS as i64))
        .rem_euclid(CLIENT_PERIOD_NS as i64);
        window.push(slack, CLIENT_PERIOD_NS as i64);
        if now_ns.saturating_sub(last_report_ns) >= 500_000_000
            && let Some(rep) = window.report_over(10, (now_ns - last_report_ns) as i64)
        {
            sync.on_payload(now, &rep.encode());
            last_report_ns = now_ns;
        }

        if fresh {
            let (pic, mean) = PhaseSync::grid_source_cadence(
                freshness.picture_interval().map(Duration::from_nanos),
                freshness.picture_mean_interval().map(Duration::from_nanos),
                freshness.median_interval().map(Duration::from_nanos),
                freshness.mean_interval().map(Duration::from_nanos),
            );
            sync.set_grid_source(pic, mean, period);
        }
        let interval = sync.interval(now, period);
        if let Some(aside) = sync.aside_changed()
            && !(transitions.is_empty() && !aside)
        {
            transitions.push((now_ns / 1_000_000, aside));
        }

        match interval {
            Some(interval) => {
                cadence.submitted_after(now, interval);
                phase_locked = true;
                grid_period = interval;
            }
            None => {
                if fresh {
                    let ready = origin + Duration::from_nanos(frames[cur_idx].1);
                    cadence.submitted_captured(now, ready);
                } else {
                    cadence.submitted(now);
                }
                if std::mem::take(&mut phase_locked) {
                    grid_period = period;
                }
            }
        }
        pacer.observe_grid_slot(cadence.deadline(), grid_period);

        let ms = now_ns / 1_000_000;
        if (1_000..4_000).contains(&ms) && phase_locked {
            seg1_locked += 1;
        } else if (10_500..14_000).contains(&ms) && sync.standing_aside() {
            seg3_aside += 1;
        } else if (17_000..20_000).contains(&ms) && phase_locked {
            seg4_relocked += 1;
        } else if (20_500..24_000).contains(&ms) && phase_locked {
            seg5_locked += 1;
        }
    }

    assert_eq!(
        transitions.len(),
        2,
        "expected exactly one stand-aside entry and one exit across full timeline, got {transitions:?}"
    );
    assert!(transitions[0].1 && (4_300..5_500).contains(&transitions[0].0));
    assert!(!transitions[1].1 && (15_800..17_000).contains(&transitions[1].0));
    assert!(seg1_locked > 150, "seg1_locked={seg1_locked}");
    assert!(seg3_aside > 180, "seg3_aside={seg3_aside}");
    assert!(seg4_relocked > 150, "seg4_relocked={seg4_relocked}");
    assert!(seg5_locked > 180, "seg5_locked={seg5_locked}");

    let max_step_ns = STREAM_PERIOD_NS / 16;
    let min_slot_ns = all_slots
        .windows(2)
        .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
        .min()
        .unwrap();
    let max_slot_ns = all_slots
        .windows(2)
        .map(|w| w[1].duration_since(w[0]).as_nanos() as u64)
        .max()
        .unwrap();
    assert!(
        min_slot_ns >= STREAM_PERIOD_NS - max_step_ns
            && max_slot_ns <= STREAM_PERIOD_NS + max_step_ns,
        "transition burst/drop detected across timeline: slot range {min_slot_ns}..{max_slot_ns} ns"
    );
}
