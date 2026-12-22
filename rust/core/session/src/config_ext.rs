//! Cross-domain validation hooks for `Config::update` and `Config::check_saved`.
//!
//! The checks here (and the catalog's `validate` ranges in `settings.toml`,
//! run by `Config::update_with`) are the one save validation both the host
//! settings API and per-device/app overrides go through: host saves call
//! [`ConfigExt::update`] directly, and override saves build a probe config
//! with it (`device_overrides::check_config_overrides`). Ranges the catalog
//! cannot state (the manual-display values and the enums below) live here so
//! the two paths cannot disagree; a value the file holds by hand is still
//! read leniently and reported where it is used.
use anyhow::{Result, bail};
use butterpollo_config::config::{Config, parse_boolean, parse_integer, unquote};
use butterpollo_input_policy::{audio_haptics, couch_menu};
use butterpollo_media_policy::{encoder_policy, framegen, stream_preset};
use rubylight_native_api::mcp_ipc::AgentGuardConfig;
use serde_json::{Map, Value};

/// Full cross-domain `Config` validation and persistence checks.
pub trait ConfigExt {
    fn update(&mut self, object: &serde_json::Map<String, serde_json::Value>) -> Result<()>;
    fn check_saved<'a>(&self, keys: impl IntoIterator<Item = &'a String>) -> Result<()>;
    fn mcp_guard_config(&self) -> AgentGuardConfig;
}

fn check_dvr_directory(value: &str) -> Result<()> {
    let path = butterpollo_config::config::unquote(value.trim()).trim();
    if let Some(refusal) = crate::network_path::refused(path) {
        let message = match refusal {
            crate::network_path::Refusal::Network => {
                r"dvr_directory cannot be a network path (\\server\share): the host would sign in to that computer with this PC's account. Pick a folder on this PC or a mapped drive letter."
            }
            crate::network_path::Refusal::Device => {
                r"dvr_directory cannot be a device path (\\.\ or \\?\, NUL, COM1 and the like). Pick a folder on this PC."
            }
        };
        bail!("{message}");
    }
    Ok(())
}

/// Whole-number settings whose saved value is clamped to the range the host
/// enforces where it reads them, so what is stored is what takes effect:
/// `ping_timeout` (1000-300000 ms), the sign-in token lifetimes
/// (60-604800 s and 60-31622400 s) and the display restore delay
/// (0-30 days in ms, the most `Config::dd_config_revert_delay` returns).
const CLAMPED: [(&str, i64, i64); 4] = [
    ("ping_timeout", 1000, 300000),
    ("session_token_ttl_seconds", 60, 604800),
    ("remember_me_refresh_token_ttl_seconds", 60, 31622400),
    ("dd_config_revert_delay", 0, 30 * 24 * 60 * 60 * 1000),
];

/// Clamp the [`CLAMPED`] settings (and a positive `update_check_interval`
/// under one hour) in a save about to be applied. A zero interval is left
/// alone: it folds into Updates `off` in `Config::update_with`, as it always
/// has. Values that are not whole numbers are left for the catalog checks
/// and the lenient readers.
fn clamp_saved(object: &mut Map<String, Value>) {
    for (key, low, high) in CLAMPED {
        clamp_one(object, key, low, high);
    }
    if let Some(value) = object.get("update_check_interval").cloned() {
        let seconds = match &value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => parse_integer(text),
            _ => None,
        };
        if seconds.is_some_and(|seconds| seconds > 0 && seconds < 3600) {
            set_saved(object, "update_check_interval", &value, 3600);
        }
    }
}

fn clamp_one(object: &mut Map<String, Value>, key: &str, low: i64, high: i64) {
    let Some(value) = object.get(key).cloned() else {
        return;
    };
    let number = match &value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => parse_integer(text),
        _ => None,
    };
    if let Some(number) = number {
        set_saved(object, key, &value, number.clamp(low, high));
    }
}

/// Store `clamped` under `key`, keeping the JSON shape the caller sent.
fn set_saved(object: &mut Map<String, Value>, key: &str, original: &Value, clamped: i64) {
    let value = match original {
        Value::String(_) => Value::String(clamped.to_string()),
        _ => Value::Number(clamped.into()),
    };
    object.insert(key.to_owned(), value);
}

fn check_enum(next: &Config, key: &str, allowed: &[&str]) -> Result<()> {
    let value = unquote(next.values[key].trim()).trim().to_ascii_lowercase();
    if !allowed.contains(&value.as_str()) {
        bail!("{key} must be one of: {}", allowed.join(", "));
    }
    Ok(())
}

fn check_enum_dash(next: &Config, key: &str, allowed: &[&str]) -> Result<()> {
    let value = unquote(next.values[key].trim())
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_");
    if !allowed.contains(&value.as_str()) {
        bail!("{key} must be one of: {}", allowed.join(", "));
    }
    Ok(())
}

fn check_bool(next: &Config, key: &str) -> Result<()> {
    if parse_boolean(&next.values[key]).is_none() {
        bail!("{key} must be true or false");
    }
    Ok(())
}

/// The manual-display values and enums a catalog range cannot state, shared
/// by host saves and override saves.
fn check_display_and_mode_values(next: &Config, changed: &dyn Fn(&str) -> bool) -> Result<()> {
    if changed("dd_manual_rotation") {
        let value = &next.values["dd_manual_rotation"];
        let Some(rotation) = parse_integer(value) else {
            bail!("dd_manual_rotation must be 0, 90, 180 or 270");
        };
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            bail!("dd_manual_rotation must be 0, 90, 180 or 270");
        }
    }
    if changed("dd_manual_refresh_rate") {
        let rate = framegen::Rate::parse(&next.values["dd_manual_refresh_rate"]).map_err(|_| {
            anyhow::anyhow!(
                "dd_manual_refresh_rate must be 1-1000 Hz with at most three decimal places"
            )
        })?;
        if rate.0 < 1000 {
            bail!("dd_manual_refresh_rate must be between 1 and 1000 Hz");
        }
    }
    if changed("dd_manual_resolution") {
        let value = unquote(next.values["dd_manual_resolution"].trim()).trim();
        let Some(at) = value.find(['x', 'X']) else {
            bail!("dd_manual_resolution must be WIDTHxHEIGHT (for example 2560x1440)");
        };
        let (width, height) = (value[..at].trim(), value[at + 1..].trim());
        let (Ok(width), Ok(height)) = (width.parse::<u32>(), height.parse::<u32>()) else {
            bail!("dd_manual_resolution must be WIDTHxHEIGHT (for example 2560x1440)");
        };
        if !(320..=7680).contains(&width) || !(200..=4320).contains(&height) {
            bail!("dd_manual_resolution width must be 320-7680 and height 200-4320");
        }
    }
    for (key, allowed) in [
        ("dd_resolution_option", &["disabled", "auto", "manual"][..]),
        ("dd_rotation_option", &["disabled", "auto", "manual"][..]),
        (
            "dd_refresh_rate_option",
            &["disabled", "auto", "prefer_highest", "manual"][..],
        ),
        (
            "dd_hdr_option",
            &["auto", "force_on", "force_off", "disabled"][..],
        ),
        (
            "virtual_display_refresh",
            &["legacy", "enabled", "480hz", "vrr", "disabled"][..],
        ),
        ("audio_capture_mode", &["system", "game", "display"][..]),
        ("mouse_mode", &["auto", "virtual_mouse", "injection"][..]),
        ("touch_mode", &["client", "mouse", "trackpad"][..]),
        (
            "couch_menu_text_scale",
            &["auto", "small", "normal", "large"][..],
        ),
        (
            "virtual_display_mode",
            &["disabled", "per_client", "shared"][..],
        ),
        (
            "encoder",
            &[
                "auto",
                "amf",
                "nvenc",
                "qsv",
                "pyrowave",
                "amdvce",
                "amdvce_experimental",
                "amdvce_ffmpeg",
                "amdvce_legacy",
                "nvenc_experimental",
                "nvenc_legacy",
                "quicksync",
            ][..],
        ),
        ("frame_pacing", &["arrival", "grid", "fixed"][..]),
        ("bitrate_adaptation", &["off", "on", "delay"][..]),
        ("updates", &["off", "tell_me", "install"][..]),
    ] {
        if changed(key) {
            check_enum(next, key, allowed)?;
        }
    }
    if changed("virtual_display_layout") {
        check_enum_dash(
            next,
            "virtual_display_layout",
            &[
                "exclusive",
                "extended",
                "extended_primary",
                "extended_isolated",
                "extended_primary_isolated",
                "ensure_active",
                "ensure_primary",
                "ensure_only_display",
            ],
        )?;
    }
    if changed("minimum_fps_target") {
        let raw = unquote(next.values["minimum_fps_target"].trim()).trim();
        let Ok(value) = raw.parse::<f64>() else {
            bail!("minimum_fps_target must be a number between 0 and 1000");
        };
        if !value.is_finite() || !(0.0..=1000.0).contains(&value) {
            bail!("minimum_fps_target must be between 0 and 1000");
        }
    }
    if changed("frame_limiter_enable")
        && parse_boolean(&next.values["frame_limiter_enable"]).is_none()
    {
        check_enum(next, "frame_limiter_enable", &["auto", "always", "off"])?;
    }
    for key in [
        "dd_activate_virtual_display",
        "stream_mic",
        "controller",
        "stream_audio",
        "keyboard",
        "mouse",
        "touch_gestures",
        "client_cursor",
    ] {
        if changed(key) {
            check_bool(next, key)?;
        }
    }
    Ok(())
}

impl ConfigExt for Config {
    fn mcp_guard_config(&self) -> AgentGuardConfig {
        let s = self.mcp_guard_settings();
        AgentGuardConfig {
            enabled: s.enabled,
            require_session_approval: s.require_session_approval,
            panic_hotkey: s.panic_hotkey,
            human_takeover_cooldown_ms: s.human_takeover_cooldown_ms,
            max_actions_per_sec: s.max_actions_per_sec,
            stuck_key_timeout_ms: s.stuck_key_timeout_ms,
            prefer_spectator_virtual_display: s.prefer_spectator_virtual_display,
        }
    }

    fn update(&mut self, object: &serde_json::Map<String, serde_json::Value>) -> Result<()> {
        let mut object = object.clone();
        clamp_saved(&mut object);
        self.update_with(&object, |next, changed| {
            if changed("dvr_directory") {
                check_dvr_directory(&next.values["dvr_directory"])?;
            }
            if changed("frame_limiter_fps_limit") {
                framegen::Rate::parse(next.get("frame_limiter_fps_limit", "0"))?;
            }
            if changed(stream_preset::SETTING)
                && !stream_preset::valid(next.get(stream_preset::SETTING, ""))
            {
                bail!(
                    "stream_preset must be one of: {}",
                    stream_preset::valid_names_list()
                );
            }
            if changed(crate::library::ROM_PROFILES_KEY) {
                crate::library::parse_rom_profiles(&next.values[crate::library::ROM_PROFILES_KEY])
                    .map_err(anyhow::Error::msg)?;
            }
            if changed(crate::nucleus::mode::KEY) {
                crate::nucleus::mode::parse(&next.values[crate::nucleus::mode::KEY])
                    .map_err(anyhow::Error::msg)?;
            }
            check_display_and_mode_values(next, changed)?;
            encoder_policy::check_amf_rate_limits(next, changed)?;
            for key in audio_haptics::SETTINGS {
                if changed(key) {
                    audio_haptics::check(key, &next.values[key])?;
                }
            }
            for key in couch_menu::chord::SETTINGS {
                if changed(key)
                    && let Some(warning) = couch_menu::chord::check(key, &next.values[key])
                        .map_err(anyhow::Error::msg)?
                {
                    tracing::warn!("{warning}");
                }
            }
            if changed(butterpollo_input_policy::input_policy::GUIDE_BUTTON_CHORD_KEY) {
                butterpollo_input_policy::input_policy::GuideButtonChord::check(
                    &next.values[butterpollo_input_policy::input_policy::GUIDE_BUTTON_CHORD_KEY],
                )
                .map_err(anyhow::Error::msg)?;
            }
            Ok(())
        })
    }

    fn check_saved<'a>(&self, keys: impl IntoIterator<Item = &'a String>) -> Result<()> {
        self.check_saved_with(keys, |key, value| {
            if key == "dvr_directory" {
                check_dvr_directory(value)?;
            }
            if key == crate::library::ROM_PROFILES_KEY {
                crate::library::parse_rom_profiles(value).map_err(anyhow::Error::msg)?;
            }
            if key == crate::steamgriddb::KEY_SETTING {
                crate::steamgriddb::check_key(value).map_err(|message| anyhow::anyhow!(message))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn saved(value: Value) -> Result<Config> {
        let mut config = Config::default();
        config.update(value.as_object().unwrap())?;
        Ok(config)
    }

    #[test]
    fn host_saves_refuse_the_values_override_saves_refuse() {
        // Catalog ranges, shared through `Config::update_with`.
        for bad in [
            json!({"fec_percentage": 81}),
            json!({"fec_percentage": -1}),
            json!({"pyrowave_critical_fec_percentage": 256}),
            json!({"max_bitrate": -10}),
            json!({"hevc_mode": 9}),
            json!({"hdr_peak_brightness": 100}),
            json!({"touch_sensitivity": 10}),
            json!({"rtx_hdr_middle_gray": 5}),
            json!({"back_button_timeout": -2}),
            json!({"back_button_timeout": 60001}),
        ] {
            assert!(saved(bad.clone()).is_err(), "expected refusal: {bad}");
        }
        // The manual-display values and enums checked here.
        for bad in [
            json!({"dd_manual_rotation": 45}),
            json!({"dd_manual_resolution": "1920*1080"}),
            json!({"dd_manual_resolution": "100x100"}),
            json!({"dd_manual_refresh_rate": 0}),
            json!({"dd_hdr_option": "always"}),
            json!({"mouse_mode": "sometimes"}),
            json!({"touch_mode": "sometimes"}),
            json!({"couch_menu_text_scale": "huge"}),
            json!({"virtual_display_refresh": "120hz"}),
            json!({"audio_capture_mode": "sometimes"}),
            json!({"frame_limiter_enable": "sometimes"}),
            json!({"controller": "maybe"}),
            json!({"touch_gestures": "maybe"}),
        ] {
            assert!(saved(bad.clone()).is_err(), "expected refusal: {bad}");
        }
        for good in [
            json!({"audio_capture_mode": "display"}),
            json!({"fec_percentage": 80}),
            json!({"pyrowave_critical_fec_percentage": 255}),
            json!({"max_bitrate": 0}),
            json!({"dd_manual_rotation": 270}),
            json!({"dd_manual_resolution": "2560x1440"}),
            json!({"dd_manual_refresh_rate": 59.94}),
            json!({"dd_hdr_option": "force_on"}),
            json!({"frame_limiter_enable": "auto"}),
            json!({"controller": true}),
            json!({"couch_menu_text_scale": "large"}),
            json!({"back_button_timeout": -1}),
            json!({"back_button_timeout": 0}),
            json!({"back_button_timeout": 500}),
        ] {
            assert!(saved(good.clone()).is_ok(), "expected save: {good}");
        }
    }

    #[test]
    fn clamped_settings_are_stored_at_the_value_the_host_uses() {
        let config = saved(json!({
            "ping_timeout": 5,
            "session_token_ttl_seconds": 9999999,
            "remember_me_refresh_token_ttl_seconds": 1,
            "update_check_interval": 100,
            "dd_config_revert_delay": 9999999999_i64,
        }))
        .unwrap();
        assert_eq!(config.values["ping_timeout"], "1000");
        assert_eq!(config.values["session_token_ttl_seconds"], "604800");
        assert_eq!(config.values["remember_me_refresh_token_ttl_seconds"], "60");
        assert_eq!(config.values["update_check_interval"], "3600");
        assert_eq!(config.values["dd_config_revert_delay"], "2592000000");
        // A zero update interval still folds into Updates off, stored nowhere.
        let config = saved(json!({"update_check_interval": 0})).unwrap();
        assert!(!config.values.contains_key("update_check_interval"));
        assert_eq!(config.get("updates", ""), "off");
    }

    #[test]
    fn workstation_preset_and_new_validations_are_enforced() {
        let config = saved(json!({
            "stream_preset": "workstation",
            "virtual_display_mode": "per_client",
            "virtual_display_layout": "Extended-Primary",
            "encoder": "amdvce",
            "frame_pacing": "fixed",
            "bitrate_adaptation": "delay",
            "updates": "install",
            "minimum_fps_target": 12.5,
            "dvr_max_ram_mb": 1024,
            "usb_max_devices": 8,
            "file_transfer_max_mb": 2048,
            "file_transfer_stream_mbps": 0,
            "clipboard_image_max_mb": 32,
            "exit_timeout": 15,
            "game_exit_grace_secs": 10,
            "library_recent_games": 20,
            "nucleus_coop_players": 2,
        }))
        .unwrap();
        assert_eq!(config.get("stream_preset", ""), "workstation");
        // Retired/unrecognized encoder names normalize to "auto" via `RETIRED_SETTINGS`.
        assert_eq!(
            saved(json!({"encoder": "bogus"}))
                .unwrap()
                .get("encoder", ""),
            "auto"
        );
        for bad in [
            json!({"stream_preset": "invalid_preset"}),
            json!({"virtual_display_mode": "bogus"}),
            json!({"virtual_display_layout": "bogus"}),
            json!({"frame_pacing": "bogus"}),
            json!({"bitrate_adaptation": "bogus"}),
            json!({"updates": "bogus"}),
            json!({"minimum_fps_target": -1}),
            json!({"minimum_fps_target": 1001}),
            json!({"dvr_max_ram_mb": 64}),
            json!({"usb_max_devices": 0}),
            json!({"usb_max_devices": 17}),
            json!({"file_transfer_max_mb": 0}),
            json!({"file_transfer_stream_mbps": -1}),
            json!({"clipboard_image_max_mb": 65}),
            json!({"exit_timeout": 301}),
            json!({"game_exit_grace_secs": 61}),
            json!({"library_recent_games": 201}),
            json!({"nucleus_coop_players": 5}),
            json!({"mcp_human_takeover_cooldown_ms": 499}),
            json!({"mcp_max_actions_per_sec": 61}),
        ] {
            assert!(saved(bad.clone()).is_err(), "expected refusal: {bad}");
        }
    }

    #[test]
    fn mcp_guard_config_matches_defaults_and_custom_settings() {
        let default_guard = Config::default().mcp_guard_config();
        assert_eq!(default_guard, AgentGuardConfig::default());
        assert!(!default_guard.enabled);
        assert!(default_guard.require_session_approval);
        assert!(default_guard.prefer_spectator_virtual_display);

        let custom = saved(json!({
            "mcp_computer_use_enabled": true,
            "mcp_require_session_approval": false,
            "mcp_panic_hotkey": "Ctrl+Shift+F12",
            "mcp_human_takeover_cooldown_ms": 12000,
            "mcp_max_actions_per_sec": 25,
            "mcp_spectator_virtual_display": false,
        }))
        .unwrap()
        .mcp_guard_config();
        assert!(custom.enabled);
        assert!(!custom.require_session_approval);
        assert_eq!(custom.panic_hotkey, "Ctrl+Shift+F12");
        assert_eq!(custom.human_takeover_cooldown_ms, 12000);
        assert_eq!(custom.max_actions_per_sec, 25);
        assert!(!custom.prefer_spectator_virtual_display);
    }
}
