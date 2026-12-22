//! Pure Couch Party Audio UI & control policy shared by Nightjar Desktop and Nightjar Android:
//! perceptual slider <-> Q15 gain mapping, stereo pan label formatting, ducking conversion, and
//! owner vs. guest control enablement.

use rubylight_native_api::party_audio::{DuckingLevel, PartyAudioState, SlotMix};
use rubylight_protocol::party_audio::{
    DUCK_CLEAR_Q15, DUCK_OFF_Q15, DUCK_SUBTLE_Q15, MAX_GAME_GAIN_Q15, UNITY_GAIN_Q15,
};

/// Slider step increment for gamepad D-pad left/right adjustments (5%).
pub const SLIDER_STEP_PCT: i16 = 5;

/// Converts a slider percentage (`0..=100` for game, `0..=200` for voice) into a perceptual
/// Q15 gain where `0 -> 0`, `100 -> 32768` (0 dB), and `200 -> 65535` (+6 dB), with a gentle
/// perceptual taper below unity so low-volume adjustments feel linear to the ear.
pub fn slider_pct_to_q15(pct: u16, max_pct: u16) -> u16 {
    let clamped = pct.min(max_pct);
    if clamped == 0 {
        return 0;
    }
    if clamped <= 100 {
        let norm = f32::from(clamped) / 100.0;
        let curved = norm.powf(1.5);
        (curved * f32::from(UNITY_GAIN_Q15))
            .round()
            .clamp(1.0, f32::from(MAX_GAME_GAIN_Q15)) as u16
    } else {
        let extra = f32::from(clamped - 100) / 100.0;
        let raw = f32::from(UNITY_GAIN_Q15) + extra * f32::from(u16::MAX - UNITY_GAIN_Q15);
        raw.round()
            .clamp(f32::from(UNITY_GAIN_Q15), f32::from(u16::MAX)) as u16
    }
}

/// Inverse of [`slider_pct_to_q15`]: maps Q15 gain back to `0..=200` slider percentage.
pub fn q15_to_slider_pct(q15: u16) -> u16 {
    if q15 == 0 {
        return 0;
    }
    if q15 <= UNITY_GAIN_Q15 {
        let norm = f32::from(q15) / f32::from(UNITY_GAIN_Q15);
        (norm.powf(1.0 / 1.5) * 100.0).round().clamp(1.0, 100.0) as u16
    } else {
        let extra = f32::from(q15 - UNITY_GAIN_Q15) / f32::from(u16::MAX - UNITY_GAIN_Q15);
        (100.0 + extra * 100.0).round().clamp(100.0, 200.0) as u16
    }
}

/// Formats a Q15 gain in decibels (`None` for silence / `0`).
pub fn gain_q15_to_db(q15: u16) -> Option<f32> {
    if q15 == 0 {
        return None;
    }
    Some(20.0 * (f32::from(q15) / f32::from(UNITY_GAIN_Q15)).log10())
}

/// Converts a [`DuckingLevel`] into wire `duck_depth_q15` and `ducking_enabled`.
pub fn ducking_to_wire(level: DuckingLevel) -> (u16, bool) {
    match level {
        DuckingLevel::Subtle => (DUCK_SUBTLE_Q15, true),
        DuckingLevel::Clear => (DUCK_CLEAR_Q15, true),
        DuckingLevel::Off | DuckingLevel::Unknown => (DUCK_OFF_Q15, false),
    }
}

/// Converts wire `(duck_depth_q15, ducking_enabled)` back into [`DuckingLevel`].
pub fn wire_to_ducking(depth_q15: u16, enabled: bool) -> DuckingLevel {
    if !enabled || depth_q15 >= 24_595 {
        DuckingLevel::Off
    } else if depth_q15 >= 12_326 {
        DuckingLevel::Subtle
    } else {
        DuckingLevel::Clear
    }
}

/// Formats a stereo pan value (`-100..=100`) into a compact indicator (`"C"`, `"L35"`, `"R50"`).
pub fn pan_short_label(pan_pct: i16) -> String {
    let clamped = pan_pct.clamp(-100, 100);
    if clamped == 0 {
        "C".into()
    } else if clamped < 0 {
        format!("L{}", clamped.unsigned_abs())
    } else {
        format!("R{clamped}")
    }
}

/// Clamps and steps a percentage slider in [`SLIDER_STEP_PCT`] increments (e.g. D-pad Left/Right).
pub fn step_volume_pct(current: u16, delta_steps: i16, max_pct: u16) -> u16 {
    let next = i32::from(current) + i32::from(delta_steps) * i32::from(SLIDER_STEP_PCT);
    next.clamp(0, i32::from(max_pct)) as u16
}

/// Clamps and steps a pan slider (`-100..=100`) in [`SLIDER_STEP_PCT`] increments.
pub fn step_pan_pct(current: i16, delta_steps: i16) -> i16 {
    let next = i32::from(current) + i32::from(delta_steps) * i32::from(SLIDER_STEP_PCT);
    next.clamp(-100, 100) as i16
}

/// Control enablement derived from a [`PartyAudioState`] snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlEnablement {
    /// Own mix sliders and ducking selector are interactive.
    pub own_mix_editable: bool,
    /// Host PC speaker mirror toggle is interactive (owner + endpoint configurable).
    pub host_output_editable: bool,
    /// Show non-owner explanation beside the PC speaker toggle.
    pub host_output_owner_only_note: bool,
    /// Show endpoint-unavailable warning beside the PC speaker toggle.
    pub host_output_unavailable_note: bool,
}

pub fn enablement(state: &PartyAudioState) -> ControlEnablement {
    let host_output_editable =
        state.active && state.caller_is_owner && state.host_output.configurable;
    let host_output_owner_only_note = state.active && !state.caller_is_owner;
    let host_output_unavailable_note =
        state.active && state.caller_is_owner && !state.host_output.configurable;
    ControlEnablement {
        own_mix_editable: state.active,
        host_output_editable,
        host_output_owner_only_note,
        host_output_unavailable_note,
    }
}

/// Whether per-slot mute/volume/pan controls should be shown for `slot` (never for self: self
/// microphone is always excluded from own bus to prevent self-echo).
pub fn slot_controls_editable(state_active: bool, slot: &SlotMix) -> bool {
    state_active && !slot.is_self
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_native_api::party_audio::{HostOutputMode, HostOutputState, OwnMix};

    #[test]
    fn perceptual_slider_curve_round_trips_every_integer_percent() {
        assert_eq!(slider_pct_to_q15(0, 100), 0);
        assert_eq!(slider_pct_to_q15(100, 100), UNITY_GAIN_Q15);
        assert_eq!(slider_pct_to_q15(200, 200), u16::MAX);
        // 50% perceptual sits quieter than linear 0.5 (~ -4.5 dB vs -6 dB linear => ~ -4.5 * 1.5 = -9 dB).
        let mid_db = gain_q15_to_db(slider_pct_to_q15(50, 100)).unwrap();
        assert!(mid_db < -8.0 && mid_db > -10.0, "mid_db={mid_db}");
        assert_eq!(gain_q15_to_db(0), None);
        for pct in 0..=200u16 {
            let q15 = slider_pct_to_q15(pct, 200);
            assert_eq!(q15_to_slider_pct(q15), pct, "pct={pct} q15={q15}");
        }
    }

    #[test]
    fn ducking_pan_and_step_helpers_behave_cleanly() {
        for level in [DuckingLevel::Off, DuckingLevel::Subtle, DuckingLevel::Clear] {
            let (depth, on) = ducking_to_wire(level);
            assert_eq!(wire_to_ducking(depth, on), level);
        }
        assert_eq!(pan_short_label(0), "C");
        assert_eq!(pan_short_label(-35), "L35");
        assert_eq!(pan_short_label(50), "R50");
        assert_eq!(step_volume_pct(95, 2, 100), 100);
        assert_eq!(step_volume_pct(5, -2, 100), 0);
        assert_eq!(step_pan_pct(-95, -2), -100);
        assert_eq!(step_pan_pct(95, 2), 100);
    }

    #[test]
    fn owner_vs_guest_enablement_rules() {
        let mut state = PartyAudioState {
            revision: 1,
            active: true,
            reason: None,
            caller_slot_id: 1,
            caller_is_owner: true,
            host_output: HostOutputState {
                mode: HostOutputMode::RemoteOnly,
                configurable: true,
                endpoint_name: Some("TV".into()),
                reason: None,
                message: None,
            },
            own_mix: OwnMix::default(),
            slots: vec![
                SlotMix {
                    slot_id: 1,
                    device_name: "Owner".into(),
                    is_owner: true,
                    is_self: true,
                    mic_active: false,
                    speaking: false,
                    muted_for_me: false,
                    volume_pct: 100,
                    pan: 0,
                },
                SlotMix {
                    slot_id: 2,
                    device_name: "Guest".into(),
                    is_owner: false,
                    is_self: false,
                    mic_active: true,
                    speaking: true,
                    muted_for_me: false,
                    volume_pct: 100,
                    pan: -35,
                },
            ],
        };
        let owner_en = enablement(&state);
        assert!(owner_en.own_mix_editable);
        assert!(owner_en.host_output_editable);
        assert!(!owner_en.host_output_owner_only_note);
        assert!(!owner_en.host_output_unavailable_note);
        assert!(!slot_controls_editable(true, &state.slots[0]));
        assert!(slot_controls_editable(true, &state.slots[1]));

        state.caller_is_owner = false;
        let guest_en = enablement(&state);
        assert!(guest_en.own_mix_editable);
        assert!(!guest_en.host_output_editable);
        assert!(guest_en.host_output_owner_only_note);

        state.caller_is_owner = true;
        state.host_output.configurable = false;
        let unavail_en = enablement(&state);
        assert!(!unavail_en.host_output_editable);
        assert!(unavail_en.host_output_unavailable_note);
    }
}
