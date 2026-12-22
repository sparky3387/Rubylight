//! Desktop settings migrations, range deserializers, and cross-layer value normalization.

use serde::Deserialize;

use super::{DEADZONE, DISPLAY_SCALES, MIC_GAIN, MIC_GAIN_STEP, RENDER_SCALE, Settings};

pub(super) fn render_scale<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    Ok(u32::deserialize(deserializer)?.clamp(*RENDER_SCALE.start(), *RENDER_SCALE.end()))
}

pub(super) fn display_scale<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let percent = u32::deserialize(deserializer)?;
    Ok(if DISPLAY_SCALES.contains(&percent) {
        percent
    } else {
        0
    })
}

pub(super) fn mcp_cooldown_ms<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    Ok(u32::deserialize(deserializer)?.clamp(500, 60_000))
}

pub(super) fn mcp_max_actions_per_sec<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    Ok(u32::deserialize(deserializer)?.clamp(
        rubylight_native_api::mcp_ipc::MIN_MAX_ACTIONS_PER_SEC,
        rubylight_native_api::mcp_ipc::MAX_MAX_ACTIONS_PER_SEC,
    ))
}

impl Settings {
    /// What every load does to settings saved by an earlier version. Idempotent.
    pub(crate) fn migrate(&mut self) {
        self.settings_version = self.settings_version.max(3);
        normalize_values(&mut SettingsValues(self));
    }
}

/// Applies raw JSON migrations for a main `settings.json` object before deserializing into
/// [`Settings`]: folds pre-7.2 retired keys (`adaptive_bitrate`/`client_hint_bitrate`/`keep_bitrate`
/// -> `lower_bitrate`, `experimental_packed_444` -> `prefer_yuv444`), runs one-time default
/// transitions (`auto_reconnect`, `ui_zoom` 100% -> Auto, `mouse_mode` Capture -> Automatic, and
/// `hide_connection_warnings` false -> true) using `settings_version`, and drops retired keys so
/// old files load cleanly without `.bad` backups.
pub(super) fn migrate_raw_settings(values: &mut serde_json::Map<String, serde_json::Value>) {
    let version = values
        .get("settings_version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if version < 1 {
        if values
            .get("auto_reconnect_default_on")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        {
            values.insert("auto_reconnect".to_owned(), true.into());
        }
        if values
            .get("ui_zoom_auto_migrated")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
            && values.get("ui_zoom").and_then(serde_json::Value::as_u64) == Some(100)
        {
            values.insert("ui_zoom".to_owned(), 0.into());
        }
        values.insert("settings_version".to_owned(), 1.into());
    }
    if version < 2 {
        // Captured was the default before Automatic: a saved Captured becomes Automatic once.
        // Desktop pointer stays, and so does a PC's, game's or profile's own mouse mode.
        if values
            .get("mouse_mode_automatic_default_on")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
            && values.get("mouse_mode").and_then(serde_json::Value::as_str) == Some("Capture")
        {
            values.insert("mouse_mode".to_owned(), "Automatic".into());
        }
        values.insert("settings_version".to_owned(), 2.into());
    }
    if version < 3 {
        // Automatic stream warnings/hints/stutter popups moved to opt-in (hide_connection_warnings
        // on by default) once on upgrade; turning them back on afterwards is kept.
        if values
            .get("hide_connection_warnings")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
        {
            values.insert("hide_connection_warnings".to_owned(), true.into());
        }
        values.insert("settings_version".to_owned(), 3.into());
    }
    fold_sharp_color(values);
    fold_lower_bitrate(values);
    drop_retired_keys(values);
}

/// Folds the retired `experimental_packed_444` key into `prefer_yuv444` (either key true -> true).
pub(super) fn fold_sharp_color(values: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(packed) = values
        .remove("experimental_packed_444")
        .and_then(|v| v.as_bool())
    {
        let existing = values
            .get("prefer_yuv444")
            .and_then(serde_json::Value::as_bool);
        let merged = match existing {
            Some(yuv) => yuv || packed,
            None => packed,
        };
        values.insert("prefer_yuv444".to_owned(), merged.into());
    }
}

/// The Lower bitrate the three switches of earlier versions chose, a missing one read as off; `None`
/// when none was saved.
fn folded_lower_bitrate(
    switches: (Option<bool>, Option<bool>, Option<bool>),
) -> Option<nightjar_policy::choices::LowerBitrate> {
    let (busy, lost, keep) = switches;
    (busy.is_some() || lost.is_some() || keep.is_some()).then(|| {
        nightjar_policy::choices::LowerBitrate::from_saved(
            busy.unwrap_or(false),
            lost.unwrap_or(false),
            keep.unwrap_or(false),
        )
    })
}

/// A PC's, game's or profile's layer (an import too) saved with Lower bitrate's three switches holds
/// that choice as its own `lower_bitrate`; a value saved under the new key wins.
pub(super) fn fold_lower_bitrate(values: &mut serde_json::Map<String, serde_json::Value>) {
    let mut take = |key: &str| values.remove(key).and_then(|value| value.as_bool());
    let switches = (
        take("adaptive_bitrate"),
        take("client_hint_bitrate"),
        take("keep_bitrate"),
    );
    if let Some(choice) = folded_lower_bitrate(switches) {
        values
            .entry("lower_bitrate")
            .or_insert_with(|| serde_json::Value::from(choice.as_str()));
    }
}

/// Drops retired desktop keys from an override layer so files from earlier versions load cleanly
/// without failing override application.
pub(super) fn drop_retired_keys(values: &mut serde_json::Map<String, serde_json::Value>) {
    for entry in nightjar_policy::settings_catalog_gen::DESKTOP_RETIRED_KEYS {
        values.remove(entry.key);
    }
}

/// A settings layer's values, main or not, for [`normalize_values`].
pub(super) trait Values {
    fn u32(&self, key: &str) -> Option<u32>;
    fn set_u32(&mut self, key: &str, value: u32);
}

/// The main settings, which hold every key.
struct SettingsValues<'a>(&'a mut Settings);

impl Values for SettingsValues<'_> {
    fn u32(&self, key: &str) -> Option<u32> {
        match key {
            "native_scale" => Some(self.0.native_scale),
            "network_grace_ms" => Some(self.0.network_grace_ms),
            "quality_min_short_edge" => Some(self.0.quality_min_short_edge),
            "quality_min_fps" => Some(self.0.quality_min_fps),
            "mic_gain" => Some(self.0.mic_gain),
            "deadzone" => Some(self.0.deadzone),
            "stick_outer_deadzone" => Some(self.0.stick_outer_deadzone),
            "trigger_deadzone" => Some(self.0.trigger_deadzone),
            _ => None,
        }
    }
    fn set_u32(&mut self, key: &str, value: u32) {
        let s = &mut *self.0;
        match key {
            "native_scale" => s.native_scale = value,
            "network_grace_ms" => s.network_grace_ms = value,
            "quality_min_short_edge" => s.quality_min_short_edge = value,
            "quality_min_fps" => s.quality_min_fps = value,
            "mic_gain" => s.mic_gain = value,
            "deadzone" => s.deadzone = value,
            "stick_outer_deadzone" => s.stick_outer_deadzone = value,
            "trigger_deadzone" => s.trigger_deadzone = value,
            _ => {}
        }
    }
}

/// A PC's, game's or profile's own values, which hold only the keys they set.
impl Values for serde_json::Map<String, serde_json::Value> {
    fn u32(&self, key: &str) -> Option<u32> {
        self.get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    }
    fn set_u32(&mut self, key: &str, value: u32) {
        self.insert(key.to_owned(), value.into());
    }
}

/// Brings a layer's saved values onto what this version offers. Every load of every layer runs it
/// (the main settings, profiles, PCs and games), and it changes nothing a second time:
/// - "Wait through network dropouts", "Minimum resolution" and "Minimum frame rate" read as the
///   nearest of the choices both clients offer (`nightjar_policy::recovery`, `::quality`).
/// - Microphone gain and the dead zones stay in their ranges.
pub(super) fn normalize_values(values: &mut impl Values) {
    use nightjar_policy::quality::{MIN_FPS_CHOICES, MIN_SHORT_EDGE_CHOICES, nearest_floor};
    let fixes: [(&str, &dyn Fn(u32) -> u32); 8] = [
        ("native_scale", &crate::stream_types::normalize_native_scale),
        (
            "network_grace_ms",
            &nightjar_policy::recovery::network_grace_ms,
        ),
        ("quality_min_short_edge", &|v: u32| {
            nearest_floor(&MIN_SHORT_EDGE_CHOICES, v)
        }),
        ("quality_min_fps", &|v: u32| {
            nearest_floor(&MIN_FPS_CHOICES, v)
        }),
        ("mic_gain", &|v: u32| {
            v.clamp(*MIC_GAIN.start(), *MIC_GAIN.end()) / MIC_GAIN_STEP * MIC_GAIN_STEP
        }),
        ("deadzone", &|v: u32| v.min(*DEADZONE.end())),
        ("stick_outer_deadzone", &|v: u32| {
            v.min(u32::from(crate::gamepad_types::MAX_STICK_OUTER_DEADZONE))
        }),
        ("trigger_deadzone", &|v: u32| {
            v.min(u32::from(crate::gamepad_types::MAX_TRIGGER_DEADZONE))
        }),
    ];
    for (key, fix) in fixes {
        if let Some(value) = values.u32(key) {
            let fixed = fix(value);
            if fixed != value {
                values.set_u32(key, fixed);
            }
        }
    }
}
