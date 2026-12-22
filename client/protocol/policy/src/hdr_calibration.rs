//! Shared policy for Nightjar's in-app 3-step HDR display calibration patterns.
//!
//! Pure logic shared by Nightjar Desktop and Nightjar Android/TV (via JNI):
//! - Exact SMPTE ST 2084 PQ OETF/EOTF, 10-bit PQ code, linear scRGB (`1.0 = 80 nits`),
//!   and SDR preview approximations.
//! - Three interactive calibration steps:
//!   1. Minimum luminance / black-level clip (`0.000..=0.500` nits)
//!   2. Peak luminance clip (`200..=4000` nits, 10% window on black surround)
//!   3. Full-frame sustained luminance / MaxFALL clip (`100..=2000` nits, 100% APL field)
//! - Per-display JSON store keyed by normalized display identity (`DisplayMatcher`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::display_profile::DisplayMatcher;
use crate::http::DisplayLuminance;
pub use rubylight_protocol::hdr_calibration::{
    HdrCalibrationVolume, MAX_FALL_NITS_MAX, MAX_FALL_NITS_MIN, MIN_LUMINANCE_MILLINITS_MAX,
    MIN_LUMINANCE_MILLINITS_MIN, PEAK_NITS_MAX, PEAK_NITS_MIN,
};

/// Neutral dark-gray surround luminance (10 nits) around the Step 1 near-black comparison patch
/// so low black-floor steps remain clearly distinguishable on both LCD and OLED panels.
pub const MIN_STEP_SURROUND_NITS: f64 = 10.0;

/// SMPTE ST 2084 peak reference luminance in nits (`cd/m^2`).
pub const PQ_MAX_NITS: f64 = 10_000.0;
/// scRGB linear white reference (`1.0 == 80 nits`).
pub const SCRGB_UNIT_NITS: f64 = 80.0;
/// Current JSON schema version of [`CalibrationStore`].
pub const STORE_VERSION: u32 = 1;

// SMPTE ST 2084 constants.
const M1: f64 = 2610.0 / 16384.0;
const M2: f64 = (2523.0 / 4096.0) * 128.0;
const C1: f64 = 3424.0 / 4096.0;
const C2: f64 = (2413.0 / 4096.0) * 32.0;
const C3: f64 = (2392.0 / 4096.0) * 32.0;

/// PQ perceptual contrast step between the reference patch and clip target on steps 2 & 3.
/// Uniform in ST 2084 perceptual space (~0.025 PQ, roughly +15% luminance) so the inner
/// pattern is unmistakably visible below the display's clip point and vanishes cleanly once
/// clipped.
const CLIP_PATTERN_PQ_DELTA: f64 = 0.025;

/// SMPTE ST 2084 inverse EOTF (OETF): absolute luminance in nits (`0..=10000`) to normalized
/// PQ signal `[0.0, 1.0]`.
#[must_use]
pub fn nits_to_pq(nits: f64) -> f64 {
    if !nits.is_finite() || nits <= 0.0 {
        return 0.0;
    }
    let y = (nits / PQ_MAX_NITS).clamp(0.0, 1.0);
    let ym1 = y.powf(M1);
    let num = C1 + C2 * ym1;
    let den = 1.0 + C3 * ym1;
    (num / den).powf(M2).clamp(0.0, 1.0)
}

/// SMPTE ST 2084 EOTF: normalized PQ signal `[0.0, 1.0]` to absolute luminance in nits
/// (`0.0..=10000.0`).
#[must_use]
pub fn pq_to_nits(pq: f64) -> f64 {
    if !pq.is_finite() || pq <= 0.0 {
        return 0.0;
    }
    let e = pq.clamp(0.0, 1.0);
    let ep = e.powf(1.0 / M2);
    let num = (ep - C1).max(0.0);
    let den = (C2 - C3 * ep).max(1e-12);
    ((num / den).powf(1.0 / M1) * PQ_MAX_NITS).clamp(0.0, PQ_MAX_NITS)
}

/// Encodes absolute luminance in nits into a 10-bit ST 2084 PQ code (`0..=1023`).
#[must_use]
pub fn nits_to_pq10(nits: f64) -> u16 {
    (nits_to_pq(nits) * 1023.0).round().clamp(0.0, 1023.0) as u16
}

/// Encodes absolute luminance in nits into linear scRGB (`1.0 == 80 nits`), used by SDL3
/// `SDL_PIXELFORMAT_RGBA64_FLOAT` (`SDL_COLORSPACE_SRGB_LINEAR`) and Android `RGBA_F16`
/// extended linear sRGB surfaces.
#[must_use]
pub fn nits_to_scrgb(nits: f64) -> f32 {
    if !nits.is_finite() || nits <= 0.0 {
        return 0.0;
    }
    (nits.min(PQ_MAX_NITS) / SCRGB_UNIT_NITS) as f32
}

/// Perceptual 8-bit sRGB preview luminance for displays currently running in SDR mode
/// (clearly labeled as preview-only in the UI).
#[must_use]
pub fn nits_to_sdr_preview(nits: f64, step: CalibrationStep) -> u8 {
    let normalized = match step {
        CalibrationStep::MinLuminance => {
            if nits > 0.5 {
                // Keep the Step 1 neutral reference surround visibly above the 0.500 nit max patch.
                0.42
            } else {
                // Stretch 0.000..=0.500 nits across a visible dark-gray range for SDR preview.
                (nits.clamp(0.0, 0.5) / 0.5).powf(0.55) * 0.35
            }
        }
        CalibrationStep::PeakLuminance | CalibrationStep::MaxFullFrame => {
            // Map PQ codes into sRGB gray so clip contrast stays legible when HDR is off.
            nits_to_pq(nits)
        }
    };
    (normalized.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The three interactive steps of the HDR calibration flow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalibrationStep {
    /// Step 1: Minimum luminance / black-level clip (`0.000..=0.500` nits).
    #[default]
    MinLuminance = 0,
    /// Step 2: Peak luminance clip (`200..=4000` nits, 10% window on black surround).
    PeakLuminance = 1,
    /// Step 3: Full-frame sustained luminance clip (`100..=2000` nits, full-screen field).
    MaxFullFrame = 2,
}

impl CalibrationStep {
    pub const ALL: [Self; 3] = [Self::MinLuminance, Self::PeakLuminance, Self::MaxFullFrame];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::MinLuminance),
            1 => Some(Self::PeakLuminance),
            2 => Some(Self::MaxFullFrame),
            _ => None,
        }
    }

    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::MinLuminance => Some(Self::PeakLuminance),
            Self::PeakLuminance => Some(Self::MaxFullFrame),
            Self::MaxFullFrame => None,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Option<Self> {
        match self {
            Self::MinLuminance => None,
            Self::PeakLuminance => Some(Self::MinLuminance),
            Self::MaxFullFrame => Some(Self::PeakLuminance),
        }
    }
}

/// One luminance level expressed simultaneously in nits, PQ `[0..1]`, 10-bit PQ, linear scRGB,
/// and 8-bit SDR preview gray.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LuminanceSample {
    pub nits: f64,
    pub pq: f32,
    pub pq10: u16,
    pub scrgb: f32,
    pub sdr_preview: u8,
}

impl LuminanceSample {
    #[must_use]
    pub fn from_nits(nits: f64, step: CalibrationStep) -> Self {
        let clamped = if nits.is_finite() {
            nits.clamp(0.0, PQ_MAX_NITS)
        } else {
            0.0
        };
        Self {
            nits: clamped,
            pq: nits_to_pq(clamped) as f32,
            pq10: nits_to_pq10(clamped),
            scrgb: nits_to_scrgb(clamped),
            sdr_preview: nits_to_sdr_preview(clamped, step),
        }
    }
}

/// Exact luminance levels and window geometry for rendering one calibration test pattern.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PatternLevels {
    pub step: CalibrationStep,
    /// Full-screen surround luminance (`0.0` nits for steps 1 & 2, `max_fall_nits` for step 3).
    pub surround: LuminanceSample,
    /// Outer comparison patch luminance (`min_nits` for step 1, `peak_nits` for step 2,
    /// `max_fall_nits` for step 3).
    pub outer_patch: LuminanceSample,
    /// Inner clip target luminance (`0.0` nits for step 1 so it blends into pure black at the
    /// panel's floor; `reference + PQ delta` for steps 2 & 3 so it clips into white at the
    /// display's peak / MaxFALL limit).
    pub inner_target: LuminanceSample,
    /// True when the outer patch fills the whole viewport (step 3: 100% APL full-frame field);
    /// false when the outer patch is a centered ~10%-area square (`~32%` of width/height).
    pub full_frame: bool,
}

/// Computes a perceptually uniform clip-target luminance above `reference_nits` in PQ space.
#[must_use]
pub fn clip_target_nits(reference_nits: f64) -> f64 {
    let pq = (nits_to_pq(reference_nits) + CLIP_PATTERN_PQ_DELTA).min(1.0);
    pq_to_nits(pq).max(reference_nits + 1.0).min(PQ_MAX_NITS)
}

/// Computes the exact test-pattern luminance samples for `step` at `volume`.
#[must_use]
pub fn pattern_for(step: CalibrationStep, volume: HdrCalibrationVolume) -> PatternLevels {
    let v = volume.normalized();
    match step {
        CalibrationStep::MinLuminance => {
            let surround = LuminanceSample::from_nits(MIN_STEP_SURROUND_NITS, step);
            let black = LuminanceSample::from_nits(0.0, step);
            let floor = LuminanceSample::from_nits(v.min_nits(), step);
            PatternLevels {
                step,
                surround,
                outer_patch: floor,
                inner_target: black,
                full_frame: false,
            }
        }
        CalibrationStep::PeakLuminance => {
            let black = LuminanceSample::from_nits(0.0, step);
            let peak = f64::from(v.peak_nits);
            let clip = clip_target_nits(peak);
            PatternLevels {
                step,
                surround: black,
                outer_patch: LuminanceSample::from_nits(peak, step),
                inner_target: LuminanceSample::from_nits(clip, step),
                full_frame: false,
            }
        }
        CalibrationStep::MaxFullFrame => {
            let fall = f64::from(v.max_fall_nits);
            let clip = clip_target_nits(fall);
            let field = LuminanceSample::from_nits(fall, step);
            PatternLevels {
                step,
                surround: field,
                outer_patch: field,
                inner_target: LuminanceSample::from_nits(clip, step),
                full_frame: true,
            }
        }
    }
}

/// Interactive state machine driving the 3-step HDR calibration wizard across Desktop and Android.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationSession {
    pub step: CalibrationStep,
    volume: HdrCalibrationVolume,
}

impl Default for CalibrationSession {
    fn default() -> Self {
        Self::new(None)
    }
}

impl CalibrationSession {
    #[must_use]
    pub fn new(initial: Option<HdrCalibrationVolume>) -> Self {
        Self {
            step: CalibrationStep::MinLuminance,
            volume: initial
                .unwrap_or(HdrCalibrationVolume::DEFAULT)
                .normalized(),
        }
    }

    #[must_use]
    pub const fn volume(&self) -> HdrCalibrationVolume {
        self.volume
    }

    #[must_use]
    pub fn pattern(&self) -> PatternLevels {
        pattern_for(self.step, self.volume)
    }

    /// Fine adjustment (`delta` in steps, negative decreases, positive increases).
    pub fn step_fine(&mut self, delta: i32) {
        self.adjust(delta, false);
    }

    /// Coarse adjustment (`delta` in coarse steps, e.g. LB/RB or Shift+Arrow).
    pub fn step_coarse(&mut self, delta: i32) {
        self.adjust(delta, true);
    }

    fn adjust(&mut self, delta: i32, coarse: bool) {
        if delta == 0 {
            return;
        }
        let steps = delta.unsigned_abs();
        let dir = delta.signum();
        for _ in 0..steps {
            match self.step {
                CalibrationStep::MinLuminance => {
                    let cur = i32::from(self.volume.min_millinits);
                    let inc = if coarse {
                        if cur < 50 || (dir < 0 && cur <= 50) {
                            10
                        } else {
                            25
                        }
                    } else if cur < 20 || (dir < 0 && cur <= 20) {
                        1
                    } else {
                        5
                    };
                    let next = (cur + dir * inc).clamp(
                        i32::from(MIN_LUMINANCE_MILLINITS_MIN),
                        i32::from(MIN_LUMINANCE_MILLINITS_MAX),
                    ) as u16;
                    self.volume.min_millinits = next;
                }
                CalibrationStep::PeakLuminance => {
                    let inc = if coarse { 100 } else { 10 };
                    let next = (i32::from(self.volume.peak_nits) + dir * inc)
                        .clamp(i32::from(PEAK_NITS_MIN), i32::from(PEAK_NITS_MAX))
                        as u16;
                    self.volume.peak_nits = next;
                    self.volume = self.volume.normalized();
                }
                CalibrationStep::MaxFullFrame => {
                    let inc = if coarse { 100 } else { 10 };
                    let max_cap = self.volume.peak_nits.min(MAX_FALL_NITS_MAX);
                    let next = (i32::from(self.volume.max_fall_nits) + dir * inc)
                        .clamp(i32::from(MAX_FALL_NITS_MIN), i32::from(max_cap))
                        as u16;
                    self.volume.max_fall_nits = next;
                }
            }
        }
        self.volume = self.volume.normalized();
    }

    /// Sets the active step's raw integer value (millinits for step 1, nits for steps 2 & 3).
    pub fn set_current_raw(&mut self, value: u16) {
        match self.step {
            CalibrationStep::MinLuminance => self.volume.min_millinits = value,
            CalibrationStep::PeakLuminance => self.volume.peak_nits = value,
            CalibrationStep::MaxFullFrame => self.volume.max_fall_nits = value,
        }
        self.volume = self.volume.normalized();
    }

    /// Raw integer value of the active step (millinits for step 1, nits for steps 2 & 3).
    #[must_use]
    pub const fn current_raw(&self) -> u16 {
        match self.step {
            CalibrationStep::MinLuminance => self.volume.min_millinits,
            CalibrationStep::PeakLuminance => self.volume.peak_nits,
            CalibrationStep::MaxFullFrame => self.volume.max_fall_nits,
        }
    }

    /// `(min, max)` integer slider bounds for the active step.
    #[must_use]
    pub const fn current_bounds(&self) -> (u16, u16) {
        match self.step {
            CalibrationStep::MinLuminance => {
                (MIN_LUMINANCE_MILLINITS_MIN, MIN_LUMINANCE_MILLINITS_MAX)
            }
            CalibrationStep::PeakLuminance => (PEAK_NITS_MIN, PEAK_NITS_MAX),
            CalibrationStep::MaxFullFrame => {
                let cap = if self.volume.peak_nits < MAX_FALL_NITS_MAX {
                    self.volume.peak_nits
                } else {
                    MAX_FALL_NITS_MAX
                };
                (MAX_FALL_NITS_MIN, cap)
            }
        }
    }

    /// Advances to the next step; returns `false` if already on the final step (ready to save).
    pub fn next_step(&mut self) -> bool {
        if let Some(next) = self.step.next() {
            self.step = next;
            true
        } else {
            false
        }
    }

    /// Returns to the previous step; returns `false` if already on step 1.
    pub fn prev_step(&mut self) -> bool {
        if let Some(prev) = self.step.prev() {
            self.step = prev;
            true
        } else {
            false
        }
    }

    /// Resets the current step's value back to [`HdrCalibrationVolume::DEFAULT`].
    pub fn reset_current(&mut self) {
        match self.step {
            CalibrationStep::MinLuminance => {
                self.volume.min_millinits = HdrCalibrationVolume::DEFAULT.min_millinits;
            }
            CalibrationStep::PeakLuminance => {
                self.volume.peak_nits = HdrCalibrationVolume::DEFAULT.peak_nits;
            }
            CalibrationStep::MaxFullFrame => {
                self.volume.max_fall_nits = HdrCalibrationVolume::DEFAULT.max_fall_nits;
            }
        }
        self.volume = self.volume.normalized();
    }

    /// Resets all three steps back to [`HdrCalibrationVolume::DEFAULT`].
    pub fn reset_all(&mut self) {
        self.volume = HdrCalibrationVolume::DEFAULT;
    }
}

/// Converts a calibrated volume into a Sunshine-compatible [`DisplayLuminance`] report.
#[must_use]
pub fn to_display_luminance(volume: HdrCalibrationVolume) -> DisplayLuminance {
    let v = volume.normalized();
    DisplayLuminance::new(
        f32::from(v.peak_nits),
        v.min_nits() as f32,
        f32::from(v.max_fall_nits),
    )
    .expect("normalized HdrCalibrationVolume always produces a valid DisplayLuminance")
}

/// Formats a compact human-readable summary of a calibrated volume, e.g. `"0.005 / 1000 / 400 nits"`.
#[must_use]
pub fn format_volume_summary(volume: HdrCalibrationVolume) -> String {
    let v = volume.normalized();
    format!(
        "{:.3} / {} / {} nits",
        v.min_nits(),
        v.peak_nits,
        v.max_fall_nits
    )
}

/// One saved per-display HDR calibration record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCalibration {
    #[serde(default)]
    pub display_name: String,
    pub min_millinits: u16,
    pub peak_nits: u16,
    pub max_fall_nits: u16,
}

impl SavedCalibration {
    #[must_use]
    pub fn new(display_name: impl Into<String>, volume: HdrCalibrationVolume) -> Self {
        let v = volume.normalized();
        Self {
            display_name: display_name.into(),
            min_millinits: v.min_millinits,
            peak_nits: v.peak_nits,
            max_fall_nits: v.max_fall_nits,
        }
    }

    #[must_use]
    pub const fn volume(&self) -> HdrCalibrationVolume {
        HdrCalibrationVolume {
            min_millinits: self.min_millinits,
            peak_nits: self.peak_nits,
            max_fall_nits: self.max_fall_nits,
        }
        .normalized()
    }
}

/// Per-display HDR calibration storage shared by Desktop (`hdr-calibration.json`) and Android.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationStore {
    #[serde(default = "default_store_version")]
    pub version: u32,
    #[serde(default)]
    pub displays: BTreeMap<String, SavedCalibration>,
}

const fn default_store_version() -> u32 {
    STORE_VERSION
}

impl Default for CalibrationStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            displays: BTreeMap::new(),
        }
    }
}

impl CalibrationStore {
    /// Parses a JSON calibration store, normalizing all saved volumes and rejecting
    /// malformed JSON or unsupported schema versions cleanly.
    #[must_use]
    pub fn from_json(json: &str) -> Option<Self> {
        let mut store: Self = serde_json::from_str(json).ok()?;
        if store.version != STORE_VERSION {
            return None;
        }
        let mut normalized = BTreeMap::new();
        for (key, saved) in store.displays {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                continue;
            }
            let vol = saved.volume();
            normalized.insert(
                trimmed.to_owned(),
                SavedCalibration::new(saved.display_name, vol),
            );
        }
        store.displays = normalized;
        Some(store)
    }

    /// Serializes this store to deterministic JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Looks up the calibrated volume for `display_id`, supporting exact match first and then
    /// `DisplayMatcher` normalization + built-in display fallback (`builtin` <-> `builtin:WxH`).
    #[must_use]
    pub fn get(&self, display_id: &str) -> Option<HdrCalibrationVolume> {
        let trimmed = display_id.trim();
        let query = DisplayMatcher::new(trimmed, "")?;
        if let Some(exact) = self.displays.get(trimmed) {
            return Some(exact.volume());
        }
        for (stored, entry) in &self.displays {
            if DisplayMatcher::new(stored, "").is_some_and(|m| m.matches(&query)) {
                return Some(entry.volume());
            }
        }
        for (stored, entry) in &self.displays {
            if DisplayMatcher::new(stored, "").is_some_and(|m| m.matches_builtin_fallback(&query)) {
                return Some(entry.volume());
            }
        }
        None
    }

    /// Saves or updates the calibrated volume for `display_id`.
    pub fn set(
        &mut self,
        display_id: &str,
        display_name: &str,
        volume: HdrCalibrationVolume,
    ) -> bool {
        let trimmed = display_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.version = STORE_VERSION;
        self.displays.insert(
            trimmed.to_owned(),
            SavedCalibration::new(display_name.trim(), volume),
        );
        true
    }

    /// Removes the saved calibration for `display_id` (matching exact or normalized keys).
    pub fn remove(&mut self, display_id: &str) -> bool {
        let trimmed = display_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.displays.remove(trimmed).is_some() {
            return true;
        }
        let Some(query) = DisplayMatcher::new(trimmed, "") else {
            return false;
        };
        let matched = self
            .displays
            .keys()
            .find(|stored| DisplayMatcher::new(stored, "").is_some_and(|m| m.matches(&query)))
            .or_else(|| {
                self.displays.keys().find(|stored| {
                    DisplayMatcher::new(stored, "")
                        .is_some_and(|m| m.matches_builtin_fallback(&query))
                })
            })
            .cloned();
        if let Some(key) = matched {
            self.displays.remove(&key);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn st2084_pq_oetf_and_eotf_round_trip_accurately() {
        assert_eq!(nits_to_pq(0.0), 0.0);
        assert_eq!(pq_to_nits(0.0), 0.0);
        assert!((nits_to_pq(10_000.0) - 1.0).abs() < 1e-6);
        assert!((pq_to_nits(1.0) - 10_000.0).abs() < 1e-3);
        // Reference ST 2084 checkpoints: 100 nits ≈ 0.5081, 1000 nits ≈ 0.7518, 4000 nits ≈ 0.9026.
        assert!((nits_to_pq(100.0) - 0.5081).abs() < 0.001);
        assert!((nits_to_pq(1000.0) - 0.7518).abs() < 0.001);
        assert!((nits_to_pq(4000.0) - 0.9026).abs() < 0.001);

        for nits in [
            0.001, 0.005, 0.05, 0.5, 10.0, 100.0, 203.0, 400.0, 1000.0, 2000.0, 4000.0,
        ] {
            let pq = nits_to_pq(nits);
            let recovered = pq_to_nits(pq);
            assert!(
                (recovered - nits).abs() <= nits * 1e-5 + 1e-6,
                "nits={nits} pq={pq} recovered={recovered}"
            );
        }
        assert_eq!(nits_to_pq10(0.0), 0);
        assert_eq!(nits_to_pq10(10_000.0), 1023);
        assert!((nits_to_scrgb(80.0) - 1.0).abs() < 1e-6);
        assert!((nits_to_scrgb(1000.0) - 12.5).abs() < 1e-5);
    }

    #[test]
    fn pattern_levels_follow_three_calibration_steps() {
        let vol = HdrCalibrationVolume {
            min_millinits: 20,
            peak_nits: 1200,
            max_fall_nits: 450,
        };
        let p1 = pattern_for(CalibrationStep::MinLuminance, vol);
        assert!(!p1.full_frame);
        assert_eq!(p1.surround.nits, MIN_STEP_SURROUND_NITS);
        assert!(p1.surround.sdr_preview > p1.outer_patch.sdr_preview);
        assert!((p1.outer_patch.nits - 0.020).abs() < 1e-9);
        assert_eq!(p1.inner_target.nits, 0.0);

        let p2 = pattern_for(CalibrationStep::PeakLuminance, vol);
        assert!(!p2.full_frame);
        assert_eq!(p2.surround.nits, 0.0);
        assert_eq!(p2.outer_patch.nits, 1200.0);
        assert!(p2.inner_target.nits > 1200.0);
        assert!(
            (p2.inner_target.pq - p2.outer_patch.pq - CLIP_PATTERN_PQ_DELTA as f32).abs() < 1e-4
        );

        let p3 = pattern_for(CalibrationStep::MaxFullFrame, vol);
        assert!(p3.full_frame);
        assert_eq!(p3.surround.nits, 450.0);
        assert_eq!(p3.outer_patch.nits, 450.0);
        assert!(p3.inner_target.nits > 450.0);
    }

    #[test]
    fn session_steps_bounds_and_peak_fall_invariant() {
        let mut s = CalibrationSession::new(None);
        assert_eq!(s.step, CalibrationStep::MinLuminance);
        assert_eq!(s.volume(), HdrCalibrationVolume::DEFAULT);

        // Fine steps below 20 millinits move by 1 millinit; coarse moves by 10.
        s.step_fine(-10);
        assert_eq!(s.volume().min_millinits, 0);
        s.step_fine(1);
        assert_eq!(s.volume().min_millinits, 1);
        s.step_coarse(2);
        assert_eq!(s.volume().min_millinits, 21);
        s.step_fine(1);
        assert_eq!(s.volume().min_millinits, 26);

        // Move to peak luminance and lower below max_fall -> max_fall clamps down.
        assert!(s.next_step());
        assert_eq!(s.step, CalibrationStep::PeakLuminance);
        s.set_current_raw(300);
        assert_eq!(s.volume().peak_nits, 300);
        assert_eq!(s.volume().max_fall_nits, 300);

        // Step 3 respects peak ceiling.
        assert!(s.next_step());
        assert_eq!(s.step, CalibrationStep::MaxFullFrame);
        assert_eq!(s.current_bounds(), (100, 300));
        s.step_coarse(5);
        assert_eq!(s.volume().max_fall_nits, 300);
        assert!(!s.next_step());
        assert!(s.prev_step());
        assert_eq!(s.step, CalibrationStep::PeakLuminance);
    }

    #[test]
    fn store_persists_per_display_with_builtin_fallback_and_normalization() {
        let mut store = CalibrationStore::default();
        let tv = HdrCalibrationVolume {
            min_millinits: 0,
            peak_nits: 1500,
            max_fall_nits: 320,
        };
        let handheld = HdrCalibrationVolume {
            min_millinits: 5,
            peak_nits: 800,
            max_fall_nits: 400,
        };
        assert!(store.set("external:lg-c3", "LG C3 OLED", tv));
        assert!(store.set("builtin", "Built-in OLED", handheld));

        let json = store.to_json();
        let loaded = CalibrationStore::from_json(&json).expect("valid store JSON");
        assert_eq!(loaded.get("external:lg-c3"), Some(tv));
        assert_eq!(loaded.get("external:LG-C3"), Some(tv));
        assert_eq!(loaded.get("builtin:1920x1080"), Some(handheld));
        assert_eq!(loaded.get("external:other"), None);

        let mut edited = loaded;
        assert!(edited.remove("external:LG-C3"));
        assert_eq!(edited.get("external:lg-c3"), None);

        // Removing a foldable panel ID must also clear the generic "builtin" fallback entry.
        assert!(edited.remove("builtin:1920x1080"));
        assert_eq!(edited.get("builtin:1920x1080"), None);
        assert_eq!(edited.get("builtin"), None);
        assert!(!edited.remove("builtin:1920x1080"));

        // Reject unsupported schema version.
        assert_eq!(
            CalibrationStore::from_json(r#"{"version": 99, "displays": {}}"#),
            None
        );
    }

    #[test]
    fn converts_volume_to_sunshine_display_luminance_and_summary() {
        let vol = HdrCalibrationVolume {
            min_millinits: 5,
            peak_nits: 1200,
            max_fall_nits: 420,
        };
        let lum = to_display_luminance(vol);
        assert_eq!(lum.max_nits, 1200.0);
        assert!((lum.min_nits - 0.005).abs() < 1e-6);
        assert_eq!(lum.max_full_frame_nits, 420.0);
        assert_eq!(format_volume_summary(vol), "0.005 / 1200 / 420 nits");
    }
}
