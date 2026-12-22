//! Tests for the post-loss freeze and access-unit admission, ported from Punktfunk's.
use super::*;

const SOF: u32 = FrameMarks::IDR;
const ANCHOR: u32 = FrameMarks::RECOVERY_ANCHOR;
const POINT: u32 = FrameMarks::RECOVERY_POINT;
const CLOSE: u32 = FrameMarks::RECOVERY_POINT | FrameMarks::RECOVERY_CLOSE;
const T: u64 = 10_000;

/// Fold `(is_keyframe, has_mark)` through the wire rule; the index of the first lift.
fn lift_at(frames: &[(bool, bool)]) -> Option<usize> {
    let mut marks = 0u32;
    for (i, &(is_kf, has_mark)) in frames.iter().enumerate() {
        let (lift, m) = reanchor_after_frame(is_kf, false, has_mark, false, false, marks);
        marks = m;
        if lift {
            return Some(i);
        }
    }
    None
}

#[test]
fn a_single_recovery_mark_does_not_lift() {
    assert_eq!(REANCHOR_MARKS_TO_LIFT, 2);
    assert_eq!(lift_at(&[(false, true)]), None);
    assert_eq!(
        lift_at(&[(false, false), (false, true), (false, false)]),
        None
    );
}

#[test]
fn the_second_recovery_mark_lifts() {
    assert_eq!(lift_at(&[(false, true), (false, true)]), Some(1));
    assert_eq!(
        lift_at(&[(false, false), (false, true), (false, false), (false, true)]),
        Some(3)
    );
}

#[test]
fn a_real_keyframe_lifts_immediately() {
    assert_eq!(lift_at(&[(true, false)]), Some(0));
    assert_eq!(lift_at(&[(false, true), (true, false)]), Some(1));
}

#[test]
fn an_anchor_lifts_immediately_whatever_the_mark_count() {
    assert_eq!(
        reanchor_after_frame(false, true, false, false, false, 0),
        (true, 0)
    );
    assert!(reanchor_after_frame(false, true, true, false, false, 1).0);
}

#[test]
fn lifted_by_marks_names_a_wave_lift_only() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    g.on_decoded(POINT, false, T);
    assert!(!g.lifted_by_marks(), "still holding after one mark");
    g.on_decoded(POINT, false, T);
    assert!(g.lifted_by_marks());
    g.arm(T);
    assert!(!g.lifted_by_marks(), "a new arm forgets the wave lift");
    g.on_decoded(SOF, true, T);
    assert!(!g.lifted_by_marks(), "an IDR lift is not a wave lift");
}

#[test]
fn a_close_mark_lifts_only_after_a_start_since_the_arm() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert_eq!(g.on_decoded(CLOSE, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(POINT, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(CLOSE, false, T), GateVerdict::Present);
    assert!(g.lifted_by_marks());
    g.arm(T);
    g.on_decoded(POINT, false, T);
    g.on_decoded(POINT, false, T);
    assert!(g.is_holding(), "two starts are not a sweep");
    assert_eq!(g.on_decoded(CLOSE, false, T), GateVerdict::Present);
}

#[test]
fn the_close_bit_latches_on_first_sight() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    g.on_decoded(POINT, false, T);
    assert_eq!(g.on_decoded(CLOSE, false, T), GateVerdict::Present);
    g.arm(T);
    g.on_decoded(CLOSE, false, T);
    g.on_decoded(POINT, false, T);
    assert!(
        g.is_holding(),
        "close then start: one wave early under the old rule"
    );
}

#[test]
fn a_clean_link_never_holds() {
    let mut g = ReanchorGate::new(0);
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Present);
    assert_eq!(g.on_decoded(SOF, true, T), GateVerdict::Present);
    assert!(!g.is_holding());
    assert!(!g.poll(0, T));
}

#[test]
fn a_gap_holds_until_the_keyframe_lifts() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(SOF, false, T), GateVerdict::Present);
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Present);
}

#[test]
fn a_gap_lifts_on_the_first_anchor_or_the_second_mark() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(ANCHOR, false, T), GateVerdict::Present);
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert_eq!(g.on_decoded(POINT, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(POINT, false, T), GateVerdict::Present);
}

#[test]
fn a_second_gap_mid_freeze_resets_the_marks() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert_eq!(g.on_decoded(POINT, false, T), GateVerdict::Hold);
    g.arm(T);
    assert_eq!(g.on_decoded(POINT, false, T), GateVerdict::Hold);
    assert_eq!(g.on_decoded(POINT, false, T), GateVerdict::Present);
}

#[test]
fn the_dropped_climb_arms_and_asks() {
    let mut g = ReanchorGate::new(5);
    assert!(!g.poll(5, T), "no climb, no ask");
    assert!(g.poll(6, T), "a climb asks for a keyframe");
    assert!(g.is_holding());
    assert!(!g.poll(6, T), "same value, no repeat ask");
}

#[test]
fn an_anchor_is_not_refrozen_by_the_same_losss_drop_climb() {
    let mut g = ReanchorGate::new(0);
    g.arm_expecting_drops(T + 10, 1);
    assert_eq!(g.on_decoded(ANCHOR, false, T + 60), GateVerdict::Present);
    assert!(!g.poll(1, T + 130), "the credited climb does not ask again");
    assert!(!g.is_holding());
    assert_eq!(g.on_decoded(0, false, T + 141), GateVerdict::Present);
}

#[test]
fn a_climb_beyond_the_credit_is_a_fresh_loss() {
    let mut g = ReanchorGate::new(0);
    g.arm_expecting_drops(T, 2);
    g.on_decoded(ANCHOR, false, T + 50);
    assert!(g.poll(3, T + 130), "one uncredited drop");
    assert!(g.is_holding());
}

#[test]
fn the_drop_credit_expires() {
    let mut g = ReanchorGate::new(0);
    g.arm_expecting_drops(T, 1);
    g.on_decoded(ANCHOR, false, T + 50);
    assert!(g.poll(1, T + DROP_CREDIT_WINDOW_MS + 1));
    assert!(g.is_holding());
}

#[test]
fn a_credited_climb_keeps_the_original_deadline() {
    let mut g = ReanchorGate::new(0);
    g.arm_expecting_drops(T, 1);
    assert!(!g.poll(1, T + 130));
    assert!(g.is_holding());
    assert!(
        g.poll(1, T + REANCHOR_FREEZE_MAX_MS + 1),
        "the backstop still asks"
    );
    assert!(g.is_holding(), "and keeps holding");
}

#[test]
fn the_no_output_streak_trips_at_three() {
    let mut g = ReanchorGate::new(0);
    assert!(!g.on_no_output(T));
    assert!(!g.on_no_output(T));
    assert!(g.on_no_output(T));
    assert!(g.is_holding());
    g.on_decoded(SOF, false, T);
    assert!(!g.on_no_output(T));
    assert!(!g.on_no_output(T));
    assert!(g.on_no_output(T));
}

#[test]
fn an_overdue_freeze_asks_again_but_keeps_holding() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert!(!g.poll(0, T));
    assert!(g.poll(0, T + REANCHOR_FREEZE_MAX_MS + 1));
    assert!(g.is_holding());
}

fn local(sei_here: bool, is_recovery_point: bool) -> LocalRecovery {
    LocalRecovery {
        sei_here,
        is_recovery_point,
    }
}

#[test]
fn a_local_recovery_point_lifts_without_the_backstop() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert!(!g.on_local_recovery(local(true, false)));
    assert_eq!(g.on_decoded(0, false, T), GateVerdict::Hold);
    assert!(g.on_local_recovery(local(false, true)));
    assert_eq!(g.on_decoded(0, false, T + 120), GateVerdict::Present);
    assert!(
        !g.poll(0, T + 120),
        "no keyframe for a stream that healed itself"
    );
}

#[test]
fn a_recovery_point_from_a_wave_before_the_loss_is_ignored() {
    let mut g = ReanchorGate::new(0);
    assert!(!g.on_local_recovery(local(true, false)));
    g.arm(T);
    assert!(!g.on_local_recovery(local(false, true)));
    assert!(g.is_holding());
    assert!(!g.on_local_recovery(local(true, false)));
    assert!(g.on_local_recovery(local(false, true)));
}

#[test]
fn a_spent_recovery_point_cannot_lift_the_next_loss() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    g.on_local_recovery(local(true, false));
    assert!(g.on_local_recovery(local(false, true)));
    g.arm(T);
    assert!(!g.on_local_recovery(local(false, true)));
    assert!(g.is_holding());
}

#[test]
fn a_client_without_a_parser_lifts_on_the_wire_alone() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    for _ in 0..8 {
        assert!(!g.on_local_recovery(LocalRecovery::NONE));
        assert_eq!(g.on_decoded(0, false, T), GateVerdict::Hold);
    }
    assert_eq!(g.on_decoded(SOF, false, T), GateVerdict::Present);
}

#[test]
fn every_arm_site_moves_the_counter_and_the_backstop_does_not() {
    let mut g = ReanchorGate::new(0);
    assert_eq!(g.arms(), 0);
    g.arm(T);
    g.arm(T);
    assert_eq!(g.arms(), 2);
    // Lift via IDR so poll's drop-climb arm site runs from a non-awaiting state.
    assert_eq!(g.on_decoded(SOF, true, T), GateVerdict::Present);
    assert!(g.poll(1, T));
    assert_eq!(g.arms(), 3);
    assert!(g.poll(1, T + REANCHOR_FREEZE_MAX_MS + 1));
    assert_eq!(g.arms(), 3, "the backstop asks, it does not arm");
}

#[test]
fn continuous_drops_while_awaiting_still_trigger_overdue_backstop() {
    let mut g = ReanchorGate::new(0);
    assert!(g.poll(1, T), "initial drop arms the freeze");
    assert!(g.is_holding());
    assert_eq!(g.arms(), 1);
    // Continuous P-frame drops during the freeze must advance last_dropped without re-arming or
    // pushing out the 500 ms backstop deadline.
    for (i, offset) in [100u64, 200, 300, 400, 499].into_iter().enumerate() {
        let dropped = (i as u64) + 2;
        assert!(
            !g.poll(dropped, T + offset),
            "drop {dropped} at +{offset} ms must not re-arm or trigger early"
        );
        assert!(g.is_holding());
        assert_eq!(g.arms(), 1);
    }
    // At the 500 ms deadline, even with another drop climbing simultaneously, the overdue backstop
    // must fire without incrementing arms.
    assert!(
        g.poll(7, T + REANCHOR_FREEZE_MAX_MS),
        "500 ms overdue backstop must fire despite continuous drops"
    );
    assert!(g.is_holding());
    assert_eq!(g.arms(), 1);
    // Further drops before the next 500 ms interval still do not starve the next backstop.
    assert!(!g.poll(8, T + REANCHOR_FREEZE_MAX_MS + 250));
    assert!(g.poll(9, T + 2 * REANCHOR_FREEZE_MAX_MS));
    assert!(g.is_holding());
    assert_eq!(g.arms(), 1);
}

#[test]
fn an_external_keyframe_request_moves_only_the_retry_deadline() {
    let mut g = ReanchorGate::new(0);
    g.keyframe_requested(T);
    assert!(!g.is_holding());
    assert_eq!(g.arms(), 0);

    assert!(g.poll(1, T));
    let request = T + REANCHOR_FREEZE_MAX_MS - 17;
    g.keyframe_requested(request);
    assert!(!g.poll(1, request + REANCHOR_FREEZE_MAX_MS - 1));
    let retry = request + REANCHOR_FREEZE_MAX_MS;
    assert!(g.poll(1, retry));
    assert_eq!(g.arms(), 1);

    // A repair in progress keeps both its mark and its longer deadline.
    assert_eq!(g.on_decoded(POINT, false, retry), GateVerdict::Hold);
    g.keyframe_requested(retry + 10);
    let close = retry + RECOVERY_MARK_PATIENCE_MS - 1;
    assert!(!g.poll(1, close));
    assert_eq!(g.on_decoded(CLOSE, false, close), GateVerdict::Present);
    assert_eq!(g.arms(), 1);
}

#[test]
fn a_live_mark_stream_pushes_the_deadline_out() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    let t = T + REANCHOR_FREEZE_MAX_MS + 10;
    assert_eq!(g.on_decoded(POINT, false, t), GateVerdict::Hold);
    assert!(!g.poll(0, t + 1));
    assert!(g.is_holding());
}

#[test]
fn a_held_ask_brings_the_reask_forward_unless_a_wave_heals() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    g.hasten(T + 600);
    g.hasten(T + 100);
    assert!(!g.poll(0, T + 99));
    assert!(g.poll(0, T + 100));
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    g.on_decoded(POINT, false, T + 10);
    g.hasten(T + 100);
    assert!(!g.poll(0, T + 100), "a wave mark keeps the backstop");
}

use AnchorEvidence::{ReferencesClean, ReferencesDamaged, Unavailable};

#[test]
fn a_damaged_anchor_does_not_lift_and_escalates_on_the_original_deadline() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    for ms in [10, 100, 300, 490] {
        assert_eq!(
            g.on_decoded_corroborated(ANCHOR, false, ReferencesDamaged, T + ms),
            GateVerdict::Hold
        );
        assert!(!g.poll(0, T + ms));
    }
    assert!(
        g.poll(0, T + REANCHOR_FREEZE_MAX_MS + 1),
        "escalate to an IDR"
    );
    assert!(g.is_holding());
    assert_eq!(
        g.on_decoded_corroborated(SOF, true, ReferencesClean, T + 600),
        GateVerdict::Present,
        "the IDR lifts"
    );
}

#[test]
fn a_corroborated_anchor_lifts_and_silence_changes_nothing() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert_eq!(
        g.on_decoded_corroborated(0, false, ReferencesClean, T),
        GateVerdict::Hold
    );
    assert_eq!(
        g.on_decoded_corroborated(ANCHOR, false, ReferencesClean, T),
        GateVerdict::Present
    );
    let mut wire = ReanchorGate::new(0);
    let mut corroborated = ReanchorGate::new(0);
    wire.arm(T);
    corroborated.arm(T);
    for marks in [0, POINT, 0, ANCHOR, SOF, 0] {
        assert_eq!(
            wire.on_decoded(marks, false, T),
            corroborated.on_decoded_corroborated(marks, false, Unavailable, T)
        );
        assert_eq!(wire.is_holding(), corroborated.is_holding());
    }
}

#[test]
fn a_damaged_frame_on_an_unfrozen_gate_holds_and_arms() {
    let mut g = ReanchorGate::new(0);
    assert_eq!(
        g.on_decoded_corroborated(0, false, ReferencesDamaged, T),
        GateVerdict::Hold
    );
    assert_eq!(g.arms(), 1);
    g.on_decoded_corroborated(0, false, ReferencesDamaged, T);
    assert_eq!(g.arms(), 1, "no second arm while frozen");
    assert!(g.poll(0, T + REANCHOR_FREEZE_MAX_MS));
}

#[test]
fn the_mark_lift_suspension_ends_after_one_frame() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    g.on_decoded_corroborated(POINT, false, ReferencesDamaged, T);
    assert_eq!(
        g.on_decoded_corroborated(POINT, false, ReferencesDamaged, T),
        GateVerdict::Present
    );
    assert_eq!(
        g.on_decoded_corroborated(0, false, ReferencesDamaged, T),
        GateVerdict::Present
    );
    assert_eq!(
        g.on_decoded_corroborated(0, false, ReferencesDamaged, T),
        GateVerdict::Hold
    );
}

#[test]
fn a_local_recovery_lift_suspends_the_damaged_rule() {
    let mut g = ReanchorGate::new(0);
    g.arm(T);
    assert!(g.on_local_recovery(local(true, true)));
    assert_eq!(
        g.on_decoded_corroborated(0, false, ReferencesDamaged, T),
        GateVerdict::Present
    );
}

#[test]
fn the_constants_keep_their_documented_values() {
    assert_eq!(REANCHOR_FREEZE_MAX_MS, 500);
    assert_eq!(FLUSH_COOLDOWN_MS, 2_000);
    const { assert!(NO_VIDEO_RETRY_MS > FLUSH_COOLDOWN_MS) };
    const { assert!(RECOVERY_MARK_PATIENCE_MS > REANCHOR_FREEZE_MAX_MS) };
}

use DecoderClass::{Lenient, Strict};

fn admit(a: &mut AuAdmission, class: DecoderClass, aus: &[(u32, u32, u32)]) -> Vec<(bool, bool)> {
    aus.iter()
        .map(|&(i, gap, marks)| {
            let s = a.note(i, gap, marks, class, None);
            (s.withhold, s.ask_keyframe)
        })
        .collect()
}

const FEED: (bool, bool) = (false, false);
const HOLD: (bool, bool) = (true, false);
const HOLD_ASK: (bool, bool) = (true, true);

#[test]
fn a_clean_stream_feeds_every_au() {
    for class in [Strict, Lenient] {
        let mut a = AuAdmission::default();
        let aus = [
            (0, 0, SOF),
            (1, 0, 0),
            (2, 0, POINT),
            (3, 0, ANCHOR),
            (4, 0, 0),
        ];
        assert_eq!(admit(&mut a, class, &aus), [FEED; 5]);
    }
}

#[test]
fn a_loss_withholds_until_the_anchor() {
    let mut a = AuAdmission::default();
    assert_eq!(admit(&mut a, Strict, &[(1, 0, SOF), (2, 0, 0)]), [FEED; 2]);
    assert_eq!(admit(&mut a, Strict, &[(4, 1, 0), (5, 0, 0)]), [HOLD; 2]);
    let anchor = a.note(6, 0, ANCHOR, Strict, None);
    assert!(!anchor.withhold);
    assert_eq!(
        anchor.ended,
        Some(Episode {
            first: 4,
            withheld: 2,
            by: Resume::Anchor
        })
    );
    assert_eq!(admit(&mut a, Strict, &[(7, 0, 0)]), [FEED]);
}

#[test]
fn an_idr_ends_withholding_and_an_immediate_anchor_is_no_episode() {
    let mut a = AuAdmission::default();
    assert_eq!(
        admit(
            &mut a,
            Strict,
            &[(1, 0, SOF), (3, 1, 0), (4, 0, SOF), (5, 0, 0)]
        ),
        [FEED, HOLD, FEED, FEED]
    );
    let mut a = AuAdmission::default();
    let s = a.note(3, 1, ANCHOR, Strict, None);
    assert!(!s.withhold);
    assert_eq!(s.ended, None);
}

#[test]
fn concealer_verdicts_decide_alone() {
    let mut a = AuAdmission::default();
    assert_eq!(admit(&mut a, Strict, &[(3, 1, 0)]), [HOLD]);
    let s = a.note(4, 0, 0, Strict, Some(Concealment::Decodable));
    assert!(!s.withhold);
    assert_eq!(s.ended.map(|e| e.by), Some(Resume::Concealed));
    let s = a.note(5, 1, 0, Strict, Some(Concealment::Unrecoverable));
    assert_eq!((s.withhold, s.ask_keyframe), HOLD_ASK);
}

#[test]
fn a_wave_start_asks_on_a_strict_decoder_and_resumes_a_lenient_one() {
    let mut a = AuAdmission::default();
    assert_eq!(
        admit(
            &mut a,
            Strict,
            &[(3, 1, 0), (4, 0, POINT), (5, 0, 0), (6, 0, CLOSE)]
        ),
        [HOLD, HOLD_ASK, HOLD_ASK, HOLD_ASK]
    );
    let idr = a.note(7, 0, SOF, Strict, None);
    assert_eq!(
        idr.ended.map(|e| (e.withheld, e.by)),
        Some((4, Resume::Idr))
    );
    let mut a = AuAdmission::default();
    assert_eq!(admit(&mut a, Lenient, &[(3, 1, 0), (4, 0, 0)]), [HOLD; 2]);
    let start = a.note(5, 0, POINT, Lenient, None);
    assert_eq!((start.withhold, start.ask_keyframe), FEED);
    assert_eq!(start.ended.map(|e| e.by), Some(Resume::WaveStart));
}

#[test]
fn uncredited_drop_mid_freeze_resets_marks_and_local_sei_without_delaying_backstop() {
    let mut g = ReanchorGate::new(0);
    assert!(g.poll(1, T), "initial drop arms freeze");
    assert_eq!(g.on_decoded(POINT, false, T + 50), GateVerdict::Hold);
    assert!(!g.on_local_recovery(local(true, false)));

    // A second uncredited drop mid-freeze invalidates both the prior wave mark and prior SEI.
    assert!(!g.poll(2, T + 100));
    assert_eq!(g.arms(), 1);
    assert!(!g.on_local_recovery(local(false, true)));
    assert_eq!(g.on_decoded(POINT, false, T + 120), GateVerdict::Hold);
    assert!(
        g.is_holding(),
        "must require a full fresh wave after the new drop"
    );
    assert_eq!(g.on_decoded(POINT, false, T + 140), GateVerdict::Present);
}

#[test]
fn a_second_gap_while_withholding_restarts_the_mark() {
    let mut a = AuAdmission::default();
    assert_eq!(
        admit(
            &mut a,
            Strict,
            &[(3, 1, 0), (4, 0, POINT), (6, 1, 0), (7, 0, 0)]
        ),
        [HOLD, HOLD_ASK, HOLD, HOLD]
    );
    let anchor = a.note(8, 0, ANCHOR, Strict, None);
    assert_eq!(anchor.ended.map(|e| (e.first, e.withheld)), Some((3, 4)));
}
