use super::*;

#[test]
fn a_full_encoder_waiting_on_its_input_is_not_a_failed_encoder() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut timer = StallTimer::new(start);
    assert!(!timer.expired(at(249), 0, || panic!("no fence read on the normal path")));
    // #267: both conversion fences still trailed their input values when the
    // first 250 ms expired. A late conversion needs time to encode afterwards.
    for ms in [250, 327, 491] {
        assert!(!timer.expired(at(ms), 0, || true));
    }
    assert!(!timer.expired(at(492), 0, || false));
    assert!(!timer.expired(at(740), 0, || false));
    assert!(timer.expired(at(741), 0, || false));
}

#[test]
fn a_stuck_input_is_bounded_and_ready_inputs_keep_the_usual_backoff() {
    let start = Instant::now();
    for attempt in [0, 1, 2, 3, u32::MAX] {
        let deadline = start + crate::stream_policy::encoder_stall_limit(attempt);
        let mut ready = StallTimer::new(start);
        assert!(!ready.expired(deadline - Duration::from_nanos(1), attempt, || false));
        assert!(ready.expired(deadline, attempt, || false));
        let mut blocked = StallTimer::new(start);
        for ms in (0..2000).step_by(5) {
            assert!(!blocked.expired(start + Duration::from_millis(ms), attempt, || true));
        }
        assert!(blocked.expired(start + Duration::from_secs(2), attempt, || true));
    }
}

#[test]
fn a_blocking_query_is_skipped_within_its_timeout_of_the_claim() {
    let now = Instant::now();
    assert!(query_fits(now, now + QUERY_TIMEOUT));
    assert!(query_fits(now, now + Duration::from_millis(5)));
    assert!(!query_fits(
        now,
        now + QUERY_TIMEOUT - Duration::from_micros(1)
    ));
    assert!(!query_fits(now, now));
    assert!(!query_fits(now + Duration::from_millis(1), now));
}

#[test]
fn recovery_waits_for_output_without_permanently_stopping_a_depth_one_encoder() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted();
    queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
    let accepted = now + Duration::from_millis(1);
    queue.submitted_at(accepted);
    let overlap = accepted + Duration::from_millis(3);
    assert_eq!(queue.admission_limit(overlap), 2);
    assert_eq!(queue.recovery_admission_limit(overlap, Some(accepted)), 1);
    assert_eq!(queue.recovery_admission_limit(overlap, None), 2);
    // If this recovery picture unexpectedly requires another input, the
    // bounded probe restores overlap well before encoder-stall recovery.
    assert_eq!(
        queue.recovery_admission_limit(accepted + Duration::from_millis(10), Some(accepted)),
        2
    );
}

#[test]
fn recovery_preserves_unknown_startup_and_preanalysis_priming() {
    let now = Instant::now();
    for depth in [None, Some(0), Some(1), Some(2), Some(7)] {
        let mut queue = AmfBacklog::new(depth);
        queue.submitted();
        assert_eq!(
            queue.recovery_admission_limit(now, Some(now)),
            queue.admission_limit(now)
        );
        assert_eq!(queue.recovery_lead(), None);
        if depth != Some(0) {
            queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
            assert_eq!(
                queue.recovery_admission_limit(now, Some(now)),
                queue.admission_limit(now)
            );
            assert_eq!(queue.recovery_lead(), None);
        }
    }
}

#[test]
fn recovery_lead_uses_fastest_complete_work_and_resets_with_the_encoder() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    for (encoding, preparation, expected) in [(5, 1, 5), (20, 3, 5), (2, 1, 2), (0, 0, 0)] {
        queue.submitted();
        queue.completed(
            now,
            Duration::from_millis(encoding),
            Duration::from_millis(preparation),
        );
        assert_eq!(queue.recovery_lead(), Some(Duration::from_millis(expected)));
    }
    assert_eq!(AmfBacklog::new(Some(0)).recovery_lead(), None);
}

fn complete(queue: &mut AmfBacklog) {
    queue.completed(
        Instant::now(),
        Duration::from_millis(5),
        Duration::from_millis(1),
    );
}

#[test]
fn depth_one_admits_conversion_near_the_next_predicted_output() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted_at(now);
    queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
    queue.submitted_at(now);
    assert_eq!(queue.admission_limit(now + Duration::from_micros(1999)), 1);
    assert_eq!(queue.admission_limit(now + Duration::from_millis(2)), 2);
    queue.submitted_at(now + Duration::from_millis(2));
    assert_eq!(
        backpressure(2, 0, queue.admission_limit(now + Duration::from_secs(1))),
        Backpressure::Encoder
    );
}

#[test]
fn each_valid_output_delays_the_next_claim_without_losing_network_overlap() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted();
    queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
    assert_eq!(
        backpressure(0, 1, queue.admission_limit(now)),
        Backpressure::None
    );
    queue.submitted_at(now);
    let later = now + Duration::from_millis(6);
    assert_eq!(queue.admission_limit(later), 2);
    queue.completed(later, Duration::from_millis(5), Duration::from_millis(1));
    assert_eq!(queue.admission_limit(later), 1);
    assert_eq!(queue.admission_limit(later + Duration::from_millis(3)), 2);
}

#[test]
fn idle_gap_between_frames_anchors_overlap_to_the_new_submission() {
    let t0 = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted_at(t0);
    // 5 ms encode, 1 ms prep -> 2 ms overlap lead (5 - (1 + 2)).
    queue.completed(t0, Duration::from_millis(5), Duration::from_millis(1));
    // Non-saturated stream sits idle for 16 ms before the next frame submits.
    let t1 = t0 + Duration::from_millis(16);
    queue.submitted_at(t1);
    assert_eq!(queue.admission_limit(t1), 1);
    assert_eq!(queue.admission_limit(t1 + Duration::from_micros(1999)), 1);
    assert_eq!(queue.admission_limit(t1 + Duration::from_millis(2)), 2);
}

#[test]
fn faster_output_shortens_the_wait_and_a_slowdown_does_not_increase_it() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    for encoding in [6, 4, 20] {
        queue.submitted();
        queue.completed(
            now,
            Duration::from_millis(encoding),
            Duration::from_millis(1),
        );
    }
    assert_eq!(queue.admission_limit(now), 1);
    assert_eq!(queue.admission_limit(now + Duration::from_millis(1)), 2);
    queue.submitted();
    queue.completed(now, Duration::from_millis(3), Duration::from_millis(4));
    assert_eq!(queue.admission_limit(now), 2);
}

#[test]
fn overlap_timing_cannot_change_unknown_or_preanalysis_requirements() {
    let now = Instant::now();
    for lookahead in [None, Some(1), Some(2), Some(7)] {
        let mut queue = AmfBacklog::new(lookahead);
        queue.submitted();
        queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
        for delay in [0, 3, 1000] {
            assert_eq!(
                queue.admission_limit(now + Duration::from_millis(delay)),
                queue.limit()
            );
        }
    }
    let queue = AmfBacklog::new(Some(0));
    assert_eq!(queue.admission_limit(now + Duration::from_secs(1)), 4);
}

#[test]
fn a_primed_pipeline_can_demonstrate_depth_one_without_a_source_pause() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted();
    queue.submitted();
    queue.completed(now, Duration::from_millis(8), Duration::from_millis(1));
    assert_eq!(queue.limit(), 2);
    assert_eq!(queue.admission_limit(now), 1);
    assert_eq!(
        backpressure(1, 0, queue.admission_limit(now)),
        Backpressure::Encoder
    );
    let next = now + Duration::from_millis(4);
    queue.completed(next, Duration::from_millis(4), Duration::from_millis(1));
    assert_eq!(queue.limit(), 1);
    assert_eq!(
        backpressure(0, 1, queue.admission_limit(next)),
        Backpressure::None
    );
    assert_eq!(queue.admission_limit(next + Duration::from_millis(1)), 2);
}

#[test]
fn a_driver_requiring_two_inputs_is_probed_only_once_and_never_stalls() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted();
    queue.submitted();
    queue.completed(now, Duration::from_millis(500), Duration::from_millis(1));
    assert_eq!(queue.admission_limit(now + Duration::from_millis(9)), 1);
    assert_eq!(queue.admission_limit(now + Duration::from_millis(10)), 2);
    for frame in 1..100 {
        let next = now + Duration::from_millis(frame * 10);
        assert_eq!(queue.admission_limit(next), 2);
        queue.submitted();
        queue.completed(next, Duration::from_millis(5), Duration::from_millis(1));
        assert_eq!(queue.limit(), 2);
        assert_eq!(queue.admission_limit(next), 2);
    }
}

#[test]
fn immediate_output_learns_one_and_waits_for_each_accepted_picture() {
    let mut queue = AmfBacklog::new(Some(0));
    assert_eq!(queue.limit(), 4);
    queue.submitted();
    complete(&mut queue);
    assert_eq!(queue.limit(), 1);
    queue.submitted();
    assert_eq!(backpressure(1, 0, queue.limit()), Backpressure::Encoder);
    complete(&mut queue);
    assert_eq!(backpressure(0, 1, queue.limit()), Backpressure::None);
}

#[test]
fn startup_can_prime_a_driver_that_needs_four_inputs() {
    let mut queue = AmfBacklog::new(Some(0));
    for pending in 0..4 {
        assert_eq!(backpressure(pending, 0, queue.limit()), Backpressure::None);
        queue.submitted();
    }
    assert_eq!(backpressure(4, 0, queue.limit()), Backpressure::Encoder);
    complete(&mut queue);
    assert_eq!(queue.limit(), 4);
    // Once it demonstrably drains further, the next claim uses fewer inputs.
    complete(&mut queue);
    assert_eq!(queue.limit(), 3);
    complete(&mut queue);
    assert_eq!(queue.limit(), 2);
    complete(&mut queue);
    assert_eq!(queue.limit(), 1);
}

#[test]
fn preanalysis_keeps_its_lookahead_even_if_output_temporarily_drains() {
    for depth in 1..AMF_SURFACE_LIMIT {
        let mut queue = AmfBacklog::new(Some(depth));
        assert_eq!(queue.limit(), (depth + 1).clamp(4, AMF_SURFACE_LIMIT));
        for _ in 0..=depth {
            queue.submitted();
        }
        for _ in 0..=depth {
            complete(&mut queue);
            assert_eq!(queue.limit(), depth + 1);
        }
        assert_eq!(backpressure(depth, 0, queue.limit()), Backpressure::None);
        assert_eq!(
            backpressure(depth + 1, 0, queue.limit()),
            Backpressure::Encoder
        );
    }
}

#[test]
fn a_driver_with_retained_inputs_keeps_producing_after_startup() {
    let mut queue = AmfBacklog::new(Some(0));
    let mut pending = 0;
    for _ in 0..100 {
        assert_eq!(backpressure(pending, 0, queue.limit()), Backpressure::None);
        queue.submitted();
        pending += 1;
        if pending == 4 {
            complete(&mut queue);
            pending -= 1;
            assert_eq!(queue.limit(), 4);
        }
    }
}

#[test]
fn unavailable_or_unsupported_driver_requirements_keep_the_existing_limit() {
    for lookahead in [None, Some(AMF_SURFACE_LIMIT), Some(usize::MAX)] {
        let mut queue = AmfBacklog::new(lookahead);
        queue.submitted();
        complete(&mut queue);
        assert_eq!(queue.limit(), DEFAULT_LIMIT);
    }
}

#[test]
fn empty_polls_and_unreturned_submissions_do_not_fake_a_shallower_pipeline() {
    let mut queue = AmfBacklog::new(Some(0));
    complete(&mut queue); // No accepted input: no observation.
    assert_eq!(queue.limit(), 4);
    queue.submitted(); // Its timestamp may expire, but no output arrived.
    queue.submitted();
    complete(&mut queue); // Only the other submission returned valid output.
    assert_eq!(queue.limit(), 2);
    for _ in 0..10 {
        queue.submitted();
        complete(&mut queue);
        assert_eq!(queue.limit(), 2);
    }
}

#[test]
fn slow_output_cannot_grow_a_learned_queue_and_recreation_starts_fresh() {
    let mut queue = AmfBacklog::new(Some(0));
    queue.submitted();
    complete(&mut queue);
    queue.submitted();
    for _ in 0..100 {
        assert_eq!(backpressure(1, 0, queue.limit()), Backpressure::Encoder);
    }
    assert_eq!(queue.limit(), 1);
    queue = AmfBacklog::new(Some(0));
    assert_eq!(queue.limit(), 4);
}

#[test]
fn sending_can_overlap_depth_one_without_starting_encoder_stall_recovery() {
    assert_eq!(backpressure(0, 1, 1), Backpressure::None);
    assert_eq!(backpressure(1, 1, 1), Backpressure::Encoder);
    assert_eq!(backpressure(0, 2, 1), Backpressure::Sender);
    assert_eq!(backpressure(0, usize::MAX, 1), Backpressure::Sender);
    assert_eq!(total_limit(1), 2);
    assert_eq!(backpressure(3, 0, 4), Backpressure::None);
    assert_eq!(backpressure(3, 1, 4), Backpressure::Sender);
}

#[test]
fn other_encoders_keep_the_previous_combined_budget() {
    for encoding in 0..=4 {
        for sending in 0..=4 {
            let expected = if encoding >= 2 {
                Backpressure::Encoder
            } else if encoding + sending >= 2 {
                Backpressure::Sender
            } else {
                Backpressure::None
            };
            assert_eq!(backpressure(encoding, sending, DEFAULT_LIMIT), expected);
        }
    }
}

#[test]
fn high_throughput_pipeline_floor_keeps_two_frames_saturated() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0)).with_pipeline_floor(DEFAULT_LIMIT);
    queue.submitted_at(now);
    queue.completed(now, Duration::from_millis(4), Duration::from_millis(1));
    assert_eq!(queue.limit(), 2);
    assert_eq!(queue.admission_limit(now), 2);
}

#[test]
fn output_thread_tightens_timed_overlap_while_keeping_depth_one_latency() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0)).with_output_thread(true);
    queue.submitted_at(now);
    // 5 ms encode + 1 ms prep - 0.5 ms margin = 3.5 ms overlap lead.
    queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
    assert_eq!(queue.limit(), 1);
    queue.submitted_at(now);
    assert_eq!(queue.admission_limit(now + Duration::from_micros(3499)), 1);
    assert_eq!(queue.admission_limit(now + Duration::from_micros(3500)), 2);
}

#[test]
fn bitrate_increases_coalesce_below_five_percent_until_the_interval_elapses() {
    let applied = 20_000;
    assert!(bitrate_increase_due(applied, applied, Duration::ZERO));
    assert!(
        bitrate_increase_due(applied, 19_999, Duration::ZERO),
        "decreases apply at once"
    );
    assert!(!bitrate_increase_due(applied, 20_001, Duration::ZERO));
    assert!(!bitrate_increase_due(
        applied,
        20_999,
        Duration::from_millis(249)
    ));
    assert!(
        bitrate_increase_due(applied, 21_000, Duration::ZERO),
        "exactly 5% is due"
    );
    assert!(bitrate_increase_due(
        applied,
        20_001,
        Duration::from_millis(250)
    ));
    assert!(bitrate_increase_due(applied, 40_000, Duration::ZERO));
    assert!(bitrate_increase_due(0, 1, Duration::ZERO));
}

#[test]
fn resetting_decreases_coalesce_below_twenty_percent_until_the_interval_elapses() {
    let applied = 20_000;
    assert!(bitrate_decrease_due(applied, applied, Duration::ZERO, true));
    assert!(!bitrate_decrease_due(applied, 19_000, Duration::ZERO, true));
    assert!(!bitrate_decrease_due(
        applied,
        19_000,
        Duration::from_millis(249),
        true
    ));
    assert!(
        bitrate_decrease_due(applied, 16_000, Duration::ZERO, true),
        "exactly 20% is due"
    );
    assert!(bitrate_decrease_due(
        applied,
        19_000,
        Duration::from_millis(250),
        true
    ));
    assert!(bitrate_decrease_due(applied, 15_000, Duration::ZERO, true));
    // In-place (dynamic bitrate) decreases never wait for the interval.
    assert!(bitrate_decrease_due(applied, 19_999, Duration::ZERO, false));
    assert!(bitrate_decrease_due(0, 0, Duration::ZERO, true));
}

#[test]
fn repeat_frames_defer_while_encoder_is_busy_unless_recovering() {
    let age = Duration::from_millis(5);
    assert!(defer_repeat_for_busy_encoder(false, 1, 2, age));
    assert!(!defer_repeat_for_busy_encoder(true, 1, 2, age));
    assert!(!defer_repeat_for_busy_encoder(false, 1, 1, age));
}

#[test]
fn a_still_desktop_cannot_keep_a_stalled_encoder_out_of_recovery() {
    let limit = crate::stream_policy::encoder_stall_limit(0);
    let mut encoding = 1;
    for since_submit in [limit - Duration::from_nanos(1), limit] {
        if !defer_repeat_for_busy_encoder(false, encoding, DEFAULT_LIMIT, since_submit) {
            encoding += 1;
        }
        assert_eq!(encoding, if since_submit < limit { 1 } else { 2 });
    }
    // The following tick must reach backpressure immediately, even though
    // the repeat just reset the submission clock.
    assert!(!defer_repeat_for_busy_encoder(
        false,
        encoding,
        DEFAULT_LIMIT,
        Duration::ZERO
    ));
    assert_eq!(
        backpressure(encoding, 0, DEFAULT_LIMIT),
        Backpressure::Encoder
    );
}

#[test]
fn preanalysis_lookahead_four_to_seven_primes_without_startup_starvation() {
    for depth in 4..AMF_SURFACE_LIMIT {
        let mut queue = AmfBacklog::new(Some(depth));
        assert_eq!(queue.limit(), depth + 1);
        for pending in 0..=depth {
            assert_eq!(
                backpressure(pending, 0, queue.limit()),
                Backpressure::None,
                "depth {depth} starved at pending {pending}"
            );
            queue.submitted();
        }
        assert_eq!(
            backpressure(depth + 1, 0, queue.limit()),
            Backpressure::Encoder
        );
        complete(&mut queue);
        assert_eq!(queue.limit(), depth + 1);
    }
}

#[test]
fn fast_loading_frame_service_time_decays_out_of_rolling_window() {
    let now = Instant::now();
    let mut queue = AmfBacklog::new(Some(0)).with_output_thread(true);
    // Steady 5 ms encode, 1 ms prep -> 3.5 ms overlap lead.
    queue.submitted_at(now);
    queue.completed(now, Duration::from_millis(5), Duration::from_millis(1));
    assert_eq!(queue.overlap_lead, Some(Duration::from_micros(3_500)));

    // A single 0.5 ms black/loading frame collapses overlap_lead to 0 temporarily.
    queue.submitted_at(now);
    queue.completed(now, Duration::from_micros(500), Duration::from_millis(1));
    assert_eq!(queue.overlap_lead, Some(Duration::ZERO));
    assert_eq!(queue.admission_limit(now), 2);

    // One slow spike does not move the window min.
    queue.submitted_at(now);
    queue.completed(now, Duration::from_millis(15), Duration::from_millis(1));
    assert_eq!(queue.overlap_lead, Some(Duration::ZERO));

    // Once SERVICE_WINDOW steady 5 ms frames complete, the loading frame ages out
    // and timed overlap recovers instead of double-queuing for the whole session.
    for i in 0..SERVICE_WINDOW {
        let t = now + Duration::from_millis(16 * (i as u64 + 1));
        queue.submitted_at(t);
        queue.completed(t, Duration::from_millis(5), Duration::from_millis(1));
    }
    assert_eq!(queue.overlap_lead, Some(Duration::from_micros(3_500)));
    let probe_at = now + Duration::from_secs(2);
    queue.submitted_at(probe_at);
    assert_eq!(
        queue.admission_limit(probe_at + Duration::from_millis(2)),
        1
    );
    assert_eq!(
        queue.admission_limit(probe_at + Duration::from_millis(4)),
        2
    );
}
