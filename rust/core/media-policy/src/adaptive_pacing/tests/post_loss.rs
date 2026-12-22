//! Tests for wired post-loss adaptive pacing edge cases (block deduplication, seed floor, ceiling lock).

use super::*;

#[test]
fn post_loss_deduplicates_keyframe_blocks_preserves_seed_floor_and_locks_ceiling_on_tick() {
    let now = Instant::now();
    let period = Duration::from_secs_f64(1. / 60.);
    // 1) A non-fast failed rate (or failed_bps/2 below 2x bitrate) never clamps below 2x bitrate.
    let mut slow_route = AdaptivePacing::new_after_loss(Some(0), Some(80_000_000));
    assert_eq!(slow_route.rate(80_000_000, DEMAND, 40_000), SEED);
    assert_eq!(slow_route.snapshot()["ceiling_kbps"], 80_000);
    let mut medium_route = AdaptivePacing::new_after_loss(Some(0), Some(120_000_000));
    assert_eq!(medium_route.rate(120_000_000, DEMAND, 40_000), SEED);
    assert_eq!(medium_route.snapshot()["ceiling_kbps"], 80_000);

    // 2) Multiple failed blocks of one keyframe do not re-trigger single-keyframe cut after an idle tick.
    let mut kf = AdaptivePacing::new_after_loss(Some(0), Some(FAST));
    kf.rate(FAST, DEMAND, 40_000);
    kf.tick(
        now,
        Traffic::default(),
        Some(0),
        period,
        40_000,
        Duration::ZERO,
    );
    kf.on_block_kind(10, 10, period, Block::Unrecoverable, true);
    let t1 = now + Duration::from_millis(500);
    // Idle tick (frames == 0) consumes `keyframe_failed` without cutting or advancing `after_frame`.
    assert_eq!(
        kf.tick(
            t1,
            Traffic::default(),
            Some(10),
            period,
            40_000,
            Duration::from_millis(2)
        ),
        None
    );
    // Second failed block of the same keyframe 10 is deduplicated and cannot trigger a cut.
    kf.on_block_kind(10, 40, period, Block::Unrecoverable, true);
    let t2 = t1 + Duration::from_millis(500);
    let traffic = Traffic {
        frames: 30,
        bytes: 2_500_000,
        packets: 2_000,
        send_losses: 0,
    };
    assert_eq!(
        kf.tick(
            t2,
            traffic,
            Some(40),
            period,
            40_000,
            Duration::from_millis(2)
        ),
        None
    );

    // 3) ProbeLoss updates `snapshot()["ceiling_kbps"]` immediately inside `tick()` before `rate()`.
    let mut lock = AdaptivePacing::new_after_loss(Some(0), Some(FAST));
    lock.rate(FAST, DEMAND, 40_000);
    lock.tick(
        now,
        Traffic::default(),
        Some(0),
        period,
        40_000,
        Duration::ZERO,
    );
    lock.on_ping(t1, &PING);
    assert_eq!(
        lock.tick(
            t1,
            traffic,
            Some(30),
            period,
            40_000,
            Duration::from_millis(2)
        ),
        Some((SEED, 90_000_000))
    );
    lock.on_block_kind(
        31,
        31,
        period,
        Block::Recovered { lost: 1, data: 10 },
        false,
    );
    lock.on_ping(t2, &PING);
    let traffic2 = Traffic {
        frames: 60,
        bytes: 5_000_000,
        packets: 4_000,
        send_losses: 0,
    };
    assert_eq!(
        lock.tick(
            t2,
            traffic2,
            Some(60),
            period,
            40_000,
            Duration::from_millis(2)
        ),
        Some((90_000_000, SEED))
    );
    assert_eq!(lock.snapshot()["ceiling_kbps"], 80_000);
}

fn wired_recovery_probe() -> Stream {
    let mut stream = Stream::fresh(true);
    stream.pacing = AdaptivePacing::new_after_loss(Some(0), Some(FAST));
    for _ in 0..30 {
        stream.pacing.rate(FAST, DEMAND, 40_000);
        stream.healthy();
    }
    assert_eq!(stream.failures(), Some((400_000_000, 200_000_000)));
    for _ in 0..17 {
        stream.healthy();
    }
    assert_eq!(stream.pacing.current(), 210_000_000);
    stream
}

#[test]
fn host_send_loss_disqualifies_a_wired_retry_across_a_budget_change() {
    // The budget can change before either signal, between the repair and
    // the host counter sample, or after the tick has handled both.
    for (before_repair, before_tick) in [(true, true), (false, true), (false, false)] {
        let mut stream = wired_recovery_probe();
        let needed = DEMAND + 5_000_000;
        let frame = stream.last + 1;
        if before_repair {
            assert_eq!(stream.pacing.rate(FAST, needed, 40_000), 200_000_000);
        }
        stream.report(frame, frame, Block::Recovered { lost: 1, data: 100 });
        if before_tick && !before_repair {
            assert_eq!(stream.pacing.rate(FAST, needed, 40_000), 200_000_000);
        }
        stream.traffic.send_losses += 1;
        stream.healthy();
        assert_eq!(stream.pacing.recovery_hold, Duration::from_secs(16));
        for _ in 0..240 {
            assert_eq!(stream.pacing.rate(FAST, needed, 40_000), 200_000_000);
            stream.healthy();
        }
    }
}

#[test]
fn one_repaired_packet_during_wired_recovery_allows_only_one_clean_retry() {
    for (hard_limit, change_budget) in [(false, false), (true, false), (true, true)] {
        let mut stream = wired_recovery_probe();
        let repair = |stream: &mut Stream| {
            let frame = stream.last + 1;
            stream.report(frame, frame, Block::Recovered { lost: 1, data: 100 });
            if change_budget {
                stream.pacing.rate(FAST, DEMAND + 5_000_000, 40_000);
                assert_eq!(stream.healthy(), None);
            } else {
                assert_eq!(stream.healthy(), Some((210_000_000, 200_000_000)));
            }
        };
        repair(&mut stream);
        for _ in 0..100 {
            assert_eq!(stream.healthy(), None);
        }
        // Idle time cannot serve out the minute of healthy delivery.
        stream.step(Some(&PING), 0, 0, Duration::from_millis(2));
        for _ in 0..120 {
            assert_eq!(stream.pacing.rate(FAST, DEMAND, 40_000), 200_000_000);
            assert_eq!(stream.healthy(), None);
        }
        for _ in 0..3 {
            stream.pacing.rate(FAST, DEMAND, 40_000);
            stream.healthy();
        }
        assert_eq!(stream.pacing.current(), 210_000_000);
        if hard_limit {
            repair(&mut stream);
        }
        for _ in 0..1_200 {
            let rate = stream.pacing.rate(FAST, DEMAND, 40_000);
            assert!(rate <= 400_000_000);
            if hard_limit {
                assert_eq!(rate, 200_000_000);
            }
            stream.healthy();
        }
        assert_eq!(
            stream.pacing.current(),
            if hard_limit { 200_000_000 } else { 400_000_000 }
        );
    }
}
