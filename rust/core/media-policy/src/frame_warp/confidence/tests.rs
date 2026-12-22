//! The camera confidence: scene cuts, the pointer, missed chunks and the HUD's steadiness.

use super::*;
use crate::frame_warp::motion::estimate;
use crate::frame_warp::motion::tests::scene;

#[test]
fn a_pan_is_one_scene_and_a_cut_is_another() {
    let a = scene(256, 144, 0.0, 0.0, 1);
    let panned = scene(256, 144, 6.0, 1.0, 2);
    let pan = scene_change(&a, &panned).unwrap();
    assert!(pan.histogram > 0.8 && pan.correlation > 0.6, "{pan:?}");
    let motion = estimate(&a, &panned).map(|m| m.confidence);
    assert!(!pan.cut(motion), "{pan:?} {motion:?}");
    // Somewhere else in the world: the blocks no longer correlate and nothing moved there.
    let elsewhere = scene(256, 144, 5_000.0, 3_000.0, 3);
    let cut = scene_change(&a, &elsewhere).unwrap();
    let motion = estimate(&a, &elsewhere).map(|m| m.confidence);
    assert!(cut.correlation < CORRELATION_CUT, "{cut:?}");
    assert!(cut.cut(motion), "{cut:?} {motion:?}");
    // A fade to black.
    let black = Thumbnail {
        luma: vec![4; 256 * 144],
        ..a.clone()
    };
    let fade = scene_change(&a, &black).unwrap();
    assert!(
        fade.histogram < HISTOGRAM_CUT && fade.cut(Some(0.9)),
        "{fade:?}"
    );
    // Two black pictures are one scene; sizes that differ are none.
    assert!(!scene_change(&black, &black).unwrap().cut(None));
    assert_eq!(scene_change(&a, &scene(128, 72, 0.0, 0.0, 4)), None);
}

#[test]
fn a_cut_or_a_pointer_drops_the_confidence_at_once() {
    let mut c = Confidence::new(false);
    assert_eq!(c.state(), State::ColdAcquiring);
    assert!((c.update(false, false, 0.5, 0) - 0.5).abs() < 1e-6);
    assert_eq!(c.update(true, false, 0.9, 10_000), 1.0);
    assert_eq!(c.state(), State::Locked);
    c.on_cut(20_000);
    assert_eq!(c.update(true, false, 0.9, 20_000), 0.0);
    assert_eq!(c.state(), State::ConfidenceDecaying);
    assert_ne!(c.flags(30_000) & meta_flags::SCENE_CUT, 0);
    // The cut's hold ends: locked again.
    assert_eq!(c.update(true, false, 0.9, 20_000 + CUT_HOLD_US), 1.0);
    assert_eq!(c.flags(20_000 + CUT_HOLD_US), 0);
    c.on_cursor(true);
    assert_eq!(c.update(true, false, 0.9, 300_000), 0.0);
    assert_eq!(c.flags(300_000), meta_flags::CURSOR_VISIBLE_PAUSE);
    // A pointer that stays unlocks; once it goes, a turn the model predicts confirms it.
    assert_eq!(
        c.update(true, false, 0.9, 300_000 + UNLOCK_AFTER_US + 1),
        0.0
    );
    assert_eq!(c.state(), State::Unlocked);
    c.on_cursor(false);
    assert_eq!(c.update(true, false, 0.9, 1_000_000), 0.0);
    c.on_check([5.0, 0.0], [5.2, 0.1], 1_010_000);
    c.on_check([4.0, 0.0], [4.1, 0.0], 1_040_000);
    assert_eq!(c.update(true, false, 0.9, 1_040_000), 1.0);
    assert_eq!(c.state(), State::Locked);
}

#[test]
fn two_missed_chunks_in_a_row_are_a_spike() {
    let mut c = Confidence::new(true);
    assert_eq!(c.state(), State::WarmPrior);
    // A warm start that the fit leaves is cold.
    c.update(false, false, 0.1, 0);
    assert_eq!(c.state(), State::ColdAcquiring);
    c.update(true, false, 0.9, 1_000);
    // One miss is noise; small predictions say nothing.
    c.on_check([0.0, 0.0], [6.0, 0.0], 10_000);
    assert_eq!(c.update(true, false, 0.9, 10_000), 1.0);
    c.on_check([0.0, 0.0], [1.0, 0.0], 20_000);
    c.on_check([0.0, 0.0], [6.0, 0.0], 40_000);
    assert_eq!(c.update(true, false, 0.9, 40_000), 0.0);
    // The picture follows again: back as soon as it confirms.
    c.on_check([6.0, 0.0], [6.0, 0.0], 70_000);
    c.on_check([6.0, 0.0], [6.0, 0.0], 100_000);
    assert_eq!(c.update(true, false, 0.9, 100_000), 1.0);
    // Spikes that stop without a confirmation hold for their time.
    c.on_check([0.0, 0.0], [-6.0, 0.0], 200_000);
    c.on_check([6.0, 0.0], [-6.0, 0.0], 230_000);
    assert_eq!(c.update(true, false, 0.9, 230_000 + SPIKE_HOLD_US - 1), 0.0);
    assert_eq!(c.update(true, false, 0.9, 230_000 + SPIKE_HOLD_US), 1.0);
    // A model that unlocks starts over cold.
    c.update(false, false, 0.2, 500_000);
    assert_eq!(c.state(), State::ColdAcquiring);
}

#[test]
fn locking_while_gated_enters_decaying_at_zero_confidence() {
    // ColdAcquiring + cursor visible: never emits a 1.0 frame when locking.
    let mut cold = Confidence::new(false);
    cold.on_cursor(true);
    assert_eq!(cold.update(true, false, 0.9, 10_000), 0.0);
    assert_eq!(cold.state(), State::ConfidenceDecaying);
    // Staying gated past UNLOCK_AFTER_US unlocks as usual.
    assert_eq!(
        cold.update(true, false, 0.9, 10_000 + UNLOCK_AFTER_US + 1),
        0.0
    );
    assert_eq!(cold.state(), State::Unlocked);

    // WarmPrior + scene cut: enters ConfidenceDecaying at 0.0, then locks once the hold ends.
    let mut warm = Confidence::new(true);
    warm.on_cut(20_000);
    assert_eq!(warm.update(true, true, 0.9, 20_000), 0.0);
    assert_eq!(warm.state(), State::ConfidenceDecaying);
    assert_eq!(warm.update(true, true, 0.9, 20_000 + CUT_HOLD_US), 1.0);
    assert_eq!(warm.state(), State::Locked);
}

#[test]
fn the_huds_steadiness_follows_how_its_masks_agree() {
    let mut hud = HudStability::default();
    let mut mask = Mask::new(0, 64, 32);
    for x in 0..10 {
        mask.set(x, 3, true);
    }
    hud.observe(&mask);
    assert!(hud.known() && hud.value() == 0.0);
    hud.observe(&mask);
    hud.observe(&mask);
    assert!((hud.value() - 0.75).abs() < 1e-6, "{}", hud.value());
    // Half the cells move.
    let mut moved = Mask::new(0, 64, 32);
    for x in 5..15 {
        moved.set(x, 3, true);
    }
    hud.observe(&moved);
    assert!(hud.value() < 0.6, "{}", hud.value());
    // Another size starts over.
    hud.observe(&Mask::new(0, 32, 16));
    assert_eq!(hud.value(), 0.0);
    assert!(!hud.known());
}

#[test]
fn pinned_stationary_cursor_resumes_after_confirmed_camera_turns_and_re_gates_on_move() {
    let mut c = Confidence::new(false);
    assert_eq!(c.update(true, false, 0.9, 100_000), 1.0);

    // Cursor appears at (960, 540): immediately gates warping.
    c.on_cursor_pos(Some([960, 540]), 200_000);
    assert_eq!(c.update(true, false, 0.9, 200_000), 0.0);
    assert!(c.cursor());

    // Still stationary before CURSOR_PINNED_AFTER_US: even confirmed turns stay gated.
    c.on_check([10.0, 0.0], [10.0, 0.0], 400_000);
    c.on_check([10.0, 0.0], [10.0, 0.0], 450_000);
    assert!(c.cursor());
    assert_eq!(c.update(true, false, 0.9, 450_000), 0.0);

    // Past CURSOR_PINNED_AFTER_US with no camera motion (idle pause menu): still gated.
    let after_pin = 200_000 + CURSOR_PINNED_AFTER_US + 50_000;
    assert_eq!(c.update(true, false, 0.9, after_pin), 0.0);
    assert!(c.cursor());

    // Two confirmed camera turns while cursor stays at exact same pixel: treated as pinned.
    c.on_check([10.0, 0.0], [10.0, 0.0], after_pin + 50_000);
    assert!(c.cursor());
    c.on_check([10.0, 0.0], [10.0, 0.0], after_pin + 100_000);
    assert!(!c.cursor());
    assert_eq!(c.update(true, false, 0.9, after_pin + 100_000), 1.0);

    // Moving the cursor by 1 px immediately re-gates warping.
    c.on_cursor_pos(Some([961, 540]), after_pin + 120_000);
    assert!(c.cursor());
    assert_eq!(c.update(true, false, 0.9, after_pin + 120_000), 0.0);

    // Hiding the cursor clears the gate immediately.
    c.on_cursor_pos(None, after_pin + 150_000);
    assert!(!c.cursor());
    assert_eq!(c.update(true, false, 0.9, after_pin + 150_000), 1.0);
}

#[test]
fn pitch_stop_sets_pitch_clamped_without_killing_horizontal_yaw_confidence() {
    let mut c = Confidence::new(false);
    assert_eq!(c.update(true, false, 0.9, 100_000), 1.0);

    // Yaw follows accurately (10 vs 10) while pitch hits +/-89 deg stop (0 vs 8).
    c.on_check([10.0, 0.0], [10.0, 8.0], 200_000);
    assert!(!c.pitch_clamped(200_000));
    c.on_check([10.0, 0.0], [10.0, 8.0], 250_000);
    assert!(c.pitch_clamped(250_000));
    assert_eq!(
        c.flags(250_000) & meta_flags::PITCH_CLAMPED,
        meta_flags::PITCH_CLAMPED
    );
    // Global confidence stays 1.0 so horizontal yaw keeps warping cleanly!
    assert_eq!(c.update(true, false, 0.9, 250_000), 1.0);

    // As soon as vertical pitch resumes moving with input, PITCH_CLAMPED clears immediately.
    c.on_check([8.0, -6.0], [8.0, -6.0], 300_000);
    assert!(!c.pitch_clamped(300_000));
    assert_eq!(c.flags(300_000) & meta_flags::PITCH_CLAMPED, 0);
}

#[test]
fn set_cursor_pos_recentering_oscillation_pins_after_confirmed_turns_and_re_gates_when_roaming() {
    let mut c = Confidence::new(false);
    assert_eq!(c.update(true, false, 0.9, 100_000), 1.0);

    // Game uses SetCursorPos(960, 540) after mouse moves: cursor bounces away and snaps back.
    c.on_cursor_pos(Some([960, 540]), 200_000);
    c.on_cursor_pos(Some([972, 540]), 216_000);
    c.on_cursor_pos(Some([960, 540]), 232_000);
    c.on_cursor_pos(Some([948, 544]), 248_000);
    c.on_cursor_pos(Some([960, 540]), 264_000);

    let after_pin = 264_000 + CURSOR_PINNED_AFTER_US + 50_000;
    c.on_cursor_pos(Some([970, 538]), after_pin);
    c.on_check([10.0, 0.0], [10.0, 0.0], after_pin + 16_000);
    c.on_cursor_pos(Some([960, 540]), after_pin + 32_000);
    c.on_check([10.0, 0.0], [10.0, 0.0], after_pin + 48_000);
    assert!(!c.cursor());
    assert_eq!(c.update(true, false, 0.9, after_pin + 48_000), 1.0);

    // Opening a menu and roaming away from the anchor immediately re-gates warping.
    c.on_cursor_pos(Some([1100, 540]), after_pin + 80_000);
    assert!(c.cursor());
    assert_eq!(c.update(true, false, 0.9, after_pin + 80_000), 0.0);
}

#[test]
fn scene_change_stats_matches_scene_change_across_inputs() {
    let thumb = |width: usize, height: usize, f: fn(usize, usize) -> u8| Thumbnail {
        width,
        height,
        luma: (0..height)
            .flat_map(|y| (0..width).map(move |x| f(x, y)))
            .collect(),
        at_us: 0,
    };
    let dark_grad = thumb(64, 40, |x, y| ((x * 3 + y * 5) % 90 + 10) as u8);
    let bright_grad = thumb(64, 40, |x, y| {
        (((x * 3 + y * 5) % 90 + 10) as u16 + 110).min(255) as u8
    });
    let flipped = thumb(64, 40, |x, y| {
        if ((x / 4) ^ (y / 4)) & 1 == 0 {
            220
        } else {
            20
        }
    });

    let stats_dark = thumbnail_stats(&dark_grad).expect("dark_grad stats");
    let stats_bright = thumbnail_stats(&bright_grad).expect("bright_grad stats");
    let stats_flipped = thumbnail_stats(&flipped).expect("flipped stats");

    assert_eq!(
        scene_change(&dark_grad, &dark_grad),
        scene_change_stats(&stats_dark, &stats_dark)
    );
    assert_eq!(
        scene_change(&dark_grad, &bright_grad),
        scene_change_stats(&stats_dark, &stats_bright)
    );
    assert_eq!(
        scene_change(&dark_grad, &flipped),
        scene_change_stats(&stats_dark, &stats_flipped)
    );
    assert!(scene_change_stats(&stats_dark, &stats_bright).is_some());
    assert!(scene_change_stats(&stats_dark, &stats_flipped).is_some());
}

#[test]
fn isolated_non_consecutive_pitch_noise_does_not_trigger_pitch_clamped() {
    let mut c = Confidence::new(false);
    assert_eq!(c.update(true, false, 0.9, 100_000), 1.0);

    // One noisy pitch stall -> pitch_misses = 1 (not clamped yet).
    c.on_check([10.0, 0.0], [10.0, 8.0], 200_000);
    assert!(!c.pitch_clamped(200_000));

    // Next chunk moves pitch in the right direction (axis_share ~ 0.36 < CONFIRMED, but NOT stalled):
    // must reset pitch_misses to 0 so a later isolated noise spike cannot false-trigger PITCH_CLAMPED.
    c.on_check([10.0, 3.0], [10.0, 8.0], 250_000);
    assert!(!c.pitch_clamped(250_000));

    // A second isolated pitch stall much later must still only be 1 miss, not 2.
    c.on_check([10.0, 0.0], [10.0, 8.0], 500_000);
    assert!(
        !c.pitch_clamped(500_000),
        "non-consecutive pitch noise must not accumulate into PITCH_CLAMPED"
    );
}
