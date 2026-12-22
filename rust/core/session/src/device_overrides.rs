//! An app's settings for one device (issue #63): `device-overrides` maps a paired device's
//! uuid to the app settings that differ on that device, so one game can stream at 60 to the TV
//! and at 120 to a handheld. A device's block holds the app's own keys: `config-overrides`, the
//! Radeon profile (`radeon-profile`, `radeon-settings`) and the managed `game-files`.
//!
//! Precedence, wherever the host resolves a stream's settings: app × device, then app, then
//! device, then host. The block's `config-overrides` win over the app's key by key (an empty
//! value is none of the block's own, as at every level). Its Radeon profile, when it names one
//! (an empty name for none), replaces the app's together with its settings. Its game files
//! replace the app's entry for the same file, section and key and add the others. The block of
//! a device that is not paired is kept and never used.
use crate::{
    config_ext::ConfigExt,
    game_files,
    state::{App, Client, PairedState, device_uuid},
};
use anyhow::{Context, Result, bail};
use butterpollo_config::config::{self, Config};
use butterpollo_media_policy::{radeon_profile, stream_preset};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The app key that holds the blocks, by device uuid.
pub const SETTING: &str = config::DEVICE_OVERRIDES_SETTING;
/// The app's general overrides, in the app and in a block.
pub const CONFIG: &str = config::DEVICE_OVERRIDES_CONFIG;
/// The app keys a block may hold.
pub const KEYS: [&str; 4] = [
    CONFIG,
    radeon_profile::PROFILE,
    radeon_profile::SETTINGS,
    game_files::SETTING,
];

/// `app` as `device` streams it: its block in `device-overrides` laid over the app's own
/// settings. The result holds no `device-overrides`.
pub fn for_device(app: &App, device: &str) -> App {
    let mut merged = app.clone();
    let blocks = merged.extra.remove(SETTING);
    let Some(block) = blocks
        .as_ref()
        .filter(|_| !device.is_empty())
        .and_then(|blocks| blocks.get(device))
        .and_then(Value::as_object)
    else {
        return merged;
    };
    if let Some(own) = block.get(CONFIG).and_then(Value::as_object) {
        let mut overrides: Map<String, Value> = merged
            .extra
            .get(CONFIG)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in own {
            // Empty strings and nulls mean "inherit the layer below", so keep the app's value.
            if value.as_str() == Some("") || value.is_null() {
                continue;
            }
            // The app's value under an earlier name of the key gives way too.
            let name = config::current_name(key);
            overrides.retain(|other, _| config::current_name(other) != name);
            overrides.insert(name.to_owned(), value.clone());
        }
        merged.extra.insert(CONFIG.into(), Value::Object(overrides));
    }
    if let Some(profile) = block
        .get(radeon_profile::PROFILE)
        .filter(|profile| !profile.is_null())
    {
        merged
            .extra
            .insert(radeon_profile::PROFILE.into(), profile.clone());
        match block
            .get(radeon_profile::SETTINGS)
            .filter(|settings| !settings.is_null())
        {
            Some(settings) => {
                merged
                    .extra
                    .insert(radeon_profile::SETTINGS.into(), settings.clone());
            }
            None => {
                merged.extra.remove(radeon_profile::SETTINGS);
            }
        }
    }
    if let Some(files) = block.get(game_files::SETTING).and_then(Value::as_array) {
        let mut list = merged
            .extra
            .get(game_files::SETTING)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for entry in files {
            match list
                .iter()
                .position(|listed| game_files::same_key(listed, entry))
            {
                Some(at) => list[at] = entry.clone(),
                None => list.push(entry.clone()),
            }
        }
        merged
            .extra
            .insert(game_files::SETTING.into(), Value::Array(list));
    }
    merged
}

/// Check an app's blocks before it is saved: an object of blocks by device id, each holding
/// only [`KEYS`], with general overrides a single device may have, a known Radeon profile and
/// valid game files.
pub fn check(extra: &BTreeMap<String, Value>) -> Result<()> {
    let blocks = match extra.get(SETTING) {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Object(blocks)) => blocks,
        Some(_) => bail!("{SETTING} must map a device's id to its settings"),
    };
    for (device, block) in blocks {
        check_block(block).with_context(|| format!("{SETTING} for device {device}"))?;
        if device.trim().is_empty() {
            bail!("{SETTING} names a device without an id");
        }
    }
    Ok(())
}

/// Validate a `config_overrides` / `config-overrides` object (or `null` when clearing).
/// When `enforce_allowed` is true, host-wide keys outside `override_allowed` are refused.
pub fn check_config_overrides(overrides: &Value, enforce_allowed: bool) -> Result<()> {
    if overrides.is_null() {
        return Ok(());
    }
    let Value::Object(map) = overrides else {
        bail!("{CONFIG} must be an object");
    };
    stream_preset::check_overrides(overrides)?;
    if enforce_allowed
        && let Some(key) = map.keys().find(|key| {
            !config::retired_name(key) && !config::override_allowed(config::current_name(key))
        })
    {
        bail!("{key} is a host-wide setting and cannot be set for one device");
    }
    let mut probe = Config::default();
    probe.update(map)?;
    probe.check_saved(map.keys())?;
    Ok(())
}

/// The paired device record's own overrides map, as the console's device editor edits it
/// (`config_overrides` on the device, where an app's is `config-overrides`).
const CLIENT_OVERRIDES: &str = "config_overrides";

/// Set one field in `client`'s own overrides map, as a device save through the console does:
/// the whole resulting map is validated by [`check_config_overrides`] with allowed enforcement
/// off (as `/api/clients/update` validates a device's map) before anything is committed, so a
/// refused map leaves `client` untouched. A `null` or empty-string value clears the field, as
/// an editor clearing one does; clearing the last field removes the map. The value is stored
/// under the key's current name, and an earlier name of the same key gives way, as in
/// [`for_device`].
pub fn set_client_config_override(client: &mut Client, key: &str, value: Value) -> Result<()> {
    let mut map: Map<String, Value> = client
        .extra
        .get(CLIENT_OVERRIDES)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let name = config::current_name(key);
    map.retain(|other, _| config::current_name(other) != name);
    if !value.is_null() && value.as_str() != Some("") {
        map.insert(name.to_owned(), value);
    }
    check_config_overrides(&Value::Object(map.clone()), false)?;
    if map.is_empty() {
        client.extra.remove(CLIENT_OVERRIDES);
    } else {
        client
            .extra
            .insert(CLIENT_OVERRIDES.into(), Value::Object(map));
    }
    Ok(())
}

/// Name `preset` (ignoring case, quotes and `-` or space for `_`, as a saved preset name is
/// read) as `client`'s stream preset, through [`set_client_config_override`]'s validation.
/// Returns the preset's canonical id.
pub fn set_client_stream_preset(client: &mut Client, preset: &str) -> Result<&'static str> {
    let preset = stream_preset::find(preset).ok_or_else(|| {
        anyhow::anyhow!(
            "stream_preset must be one of: {}",
            stream_preset::valid_names_list()
        )
    })?;
    set_client_config_override(
        client,
        stream_preset::SETTING,
        Value::String(preset.id.clone()),
    )?;
    Ok(&preset.id)
}

/// Name `preset` as the stream preset of the paired device `device` (its base uuid, a second
/// screen's uuid included) in `state`, with the same validation as a device save. The caller
/// persists `state` (the console clones, saves, then swaps, so a failed save changes nothing
/// anywhere). Returns the preset's canonical id.
pub fn set_device_stream_preset(
    state: &mut PairedState,
    device: &str,
    preset: &str,
) -> Result<&'static str> {
    let device = device_uuid(device);
    let client = state
        .clients
        .iter_mut()
        .find(|client| client.uuid == device)
        .ok_or_else(|| anyhow::anyhow!("no paired device {device}"))?;
    set_client_stream_preset(client, preset)
}

fn check_block(block: &Value) -> Result<()> {
    let Value::Object(block) = block else {
        bail!("its settings must be an object");
    };
    if let Some(key) = block.keys().find(|key| !KEYS.contains(&key.as_str())) {
        bail!(
            "{key} cannot be set for one device; a device's block holds {}",
            KEYS.join(", ")
        );
    }
    if let Some(overrides) = block.get(CONFIG) {
        if !overrides.is_object() {
            bail!("{CONFIG} must be an object");
        }
        check_config_overrides(overrides, true)?;
    }
    let radeon: BTreeMap<String, Value> = [radeon_profile::PROFILE, radeon_profile::SETTINGS]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), block.get(key)?.clone())))
        .collect();
    radeon_profile::check(&radeon)?;
    if let Some(list) = block.get(game_files::SETTING) {
        game_files::parse(list)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app(extra: Value) -> App {
        let mut app: App =
            serde_json::from_value(json!({"name": "RDR2", "cmd": "rdr2.exe"})).unwrap();
        app.extra = serde_json::from_value(extra).unwrap();
        app
    }

    #[test]
    fn a_devices_block_wins_over_the_app_key_by_key() {
        let app = app(json!({
            "config-overrides": {"frame_limiter_fps_limit": 59, "gamepad": "ds4", "stream_preset": "reference"},
            "device-overrides": {
                "handheld": {"config-overrides": {"frame_limiter_fps_limit": 120, "stream_preset": "lowest_latency", "gamepad": ""}},
                "tv": {"config-overrides": {"stream_preset": null}}
            }
        }));
        let handheld = for_device(&app, "handheld");
        assert_eq!(
            handheld.extra[CONFIG],
            json!({"frame_limiter_fps_limit": 120, "gamepad": "ds4", "stream_preset": "lowest_latency"})
        );
        assert!(!handheld.extra.contains_key(SETTING));
        // A null preset and an empty value are none of the block's own.
        assert_eq!(for_device(&app, "tv").extra[CONFIG], app.extra[CONFIG]);
        // Another device, and an app without blocks, get the app as it is.
        let phone = for_device(&app, "phone");
        assert_eq!(phone.extra[CONFIG], app.extra[CONFIG]);
        assert!(!phone.extra.contains_key(SETTING));
        assert_eq!(for_device(&app, "").extra[CONFIG], app.extra[CONFIG]);
        // A block for a device the app has no overrides of its own for still applies.
        let bare = self::app(
            json!({"device-overrides": {"tv": {"config-overrides": {"max_bitrate": 20000}}}}),
        );
        assert_eq!(
            for_device(&bare, "tv").extra[CONFIG],
            json!({"max_bitrate": 20000})
        );
    }

    #[test]
    fn an_earlier_name_of_a_key_gives_way_to_the_blocks() {
        let app = app(json!({
            "config-overrides": {"rtx_hdr_peak_brightness": 1000},
            "device-overrides": {"tv": {"config-overrides": {"hdr_peak_brightness": 600}}}
        }));
        assert_eq!(
            for_device(&app, "tv").extra[CONFIG],
            json!({"hdr_peak_brightness": 600})
        );
    }

    #[test]
    fn a_devices_radeon_profile_replaces_the_apps_with_its_settings() {
        let app = app(json!({
            "radeon-profile": "custom",
            "radeon-settings": {"chill.enabled": true},
            "device-overrides": {
                "tv": {"radeon-profile": "smoothness"},
                "phone": {"radeon-profile": ""},
                "handheld": {"config-overrides": {}}
            }
        }));
        let tv = for_device(&app, "tv");
        assert_eq!(tv.extra[radeon_profile::PROFILE], "smoothness");
        assert!(!tv.extra.contains_key(radeon_profile::SETTINGS));
        let phone = for_device(&app, "phone");
        assert!(
            radeon_profile::selected(&phone.extra, Some(60))
                .unwrap()
                .is_none()
        );
        let handheld = for_device(&app, "handheld");
        assert_eq!(handheld.extra[radeon_profile::PROFILE], "custom");
        assert_eq!(
            handheld.extra[radeon_profile::SETTINGS],
            json!({"chill.enabled": true})
        );
    }

    #[test]
    fn a_devices_game_files_replace_the_same_key_and_add_the_rest() {
        let limit = |value: Value| json!({"path": "OptiScaler.ini", "section": "Framerate", "key": "FramerateLimit", "value": value});
        let app = app(json!({
            "game-files": [limit(json!("{stream_fps-1}")), {"path": "a.ini", "section": "", "key": "k", "value": 1}],
            "device-overrides": {"handheld": {"game-files": [
                {"path": "optiscaler.INI", "section": "framerate", "key": "frameratelimit", "value": "{stream_fps}"},
                {"path": "b.ini", "section": "", "key": "k", "value": 2}
            ]}}
        }));
        let entries = game_files::entries(&for_device(&app, "handheld").extra).unwrap();
        let values: Vec<(&str, Value)> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.value.clone()))
            .collect();
        assert_eq!(
            values,
            [
                ("optiscaler.INI", json!("{stream_fps}")),
                ("a.ini", json!(1)),
                ("b.ini", json!(2))
            ]
        );
        assert_eq!(
            game_files::entries(&for_device(&app, "tv").extra)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn blocks_are_checked_when_the_app_is_saved() {
        let check = |blocks: Value| super::check(&app(json!({"device-overrides": blocks})).extra);
        check(json!({
            "handheld": {
                "config-overrides": {"frame_limiter_fps_limit": 120, "stream_preset": "lowest_latency"},
                "radeon-profile": "smoothness",
                "game-files": [{"path": "OptiScaler.ini", "section": "Framerate", "key": "FramerateLimit", "value": "{stream_fps}"}]
            },
            // A device that is no longer paired keeps its block.
            "gone": {}
        }))
        .unwrap();
        check(json!(null)).unwrap();
        assert!(super::check(&app(json!({})).extra).is_ok());
        for bad in [
            json!([]),
            json!({"tv": []}),
            json!({"tv": {"cmd": "other.exe"}}),
            json!({"tv": {"config-overrides": {"port": 48000}}}),
            json!({"tv": {"config-overrides": {"stream_preset": "fastest"}}}),
            json!({"tv": {"config-overrides": "x"}}),
            json!({"tv": {"radeon-profile": "turbo"}}),
            json!({"tv": {"radeon-settings": {"chill.enabled": true}}}),
            json!({"tv": {"game-files": [{"path": "x.txt", "key": "k", "value": 1}]}}),
            json!({"": {}}),
        ] {
            assert!(check(bad.clone()).is_err(), "{bad}");
        }
        let error = check(json!({"tv": {"config-overrides": {"port": 48000}}})).unwrap_err();
        assert!(format!("{error:#}").contains("device tv"), "{error:#}");
    }

    #[test]
    fn check_config_overrides_validates_known_override_values() {
        check_config_overrides(&json!(null), false).unwrap();
        check_config_overrides(
            &json!({
                "fec_percentage": 20,
                "max_bitrate": 50000,
                "dd_manual_resolution": "2560x1440",
                "dd_manual_refresh_rate": 59.94,
                "dd_manual_rotation": 90,
                "dd_hdr_option": "force_on",
                "hevc_mode": 2,
                "frame_limiter_enable": "auto"
            }),
            true,
        )
        .unwrap();
        for ok in [
            json!({"dd_manual_resolution": "2560X1440"}),
            json!({"frame_limiter_enable": "always"}),
            json!({"frame_limiter_enable": "off"}),
            json!({"frame_limiter_enable": true}),
            json!({"frame_limiter_enable": false}),
        ] {
            check_config_overrides(&ok, true).unwrap();
        }
        for bad in [
            json!({"frame_limiter_enable": "sometimes"}),
            json!({"fec_percentage": 15.5}),
            json!({"fec_percentage": 250}),
            json!({"fec_percentage": -1}),
            json!({"max_bitrate": -10}),
            json!({"max_bitrate": 12000.5}),
            json!({"dd_manual_resolution": "1920*1080"}),
            json!({"dd_manual_resolution": "100x100"}),
            json!({"dd_manual_refresh_rate": 59.9401}),
            json!({"dd_manual_refresh_rate": 0}),
            json!({"dd_manual_rotation": 45}),
            json!({"dd_hdr_option": "always"}),
            json!({"hevc_mode": 9}),
            json!({"phase_lock": "maybe"}),
        ] {
            assert!(
                check_config_overrides(&bad, false).is_err(),
                "expected invalid override to fail: {bad}"
            );
        }
    }

    fn device(extra: Value) -> Client {
        let mut client: Client = serde_json::from_value(json!({
            "name": "TV", "cert": "", "uuid": "tv"
        }))
        .unwrap();
        if let Value::Object(extra) = extra {
            client.extra = extra.into_iter().collect();
        }
        client
    }

    #[test]
    fn setting_a_devices_preset_validates_and_stores_its_canonical_name() {
        let mut client = device(json!({"config_overrides": {"max_bitrate": 20000}}));
        assert_eq!(
            set_client_stream_preset(&mut client, "Lowest-Latency").unwrap(),
            "lowest_latency"
        );
        assert_eq!(
            client.extra["config_overrides"],
            json!({"max_bitrate": 20000, "stream_preset": "lowest_latency"})
        );
        // An unknown preset and a value the host refuses are refused whole: nothing changes.
        for bad in ["fastest", "turbo"] {
            let before = client.extra.clone();
            assert!(set_client_stream_preset(&mut client, bad).is_err(), "{bad}");
            assert_eq!(client.extra, before, "{bad}");
        }
        let before = client.extra.clone();
        assert!(
            set_client_config_override(&mut client, "stream_preset", json!("fastest")).is_err()
        );
        assert_eq!(client.extra, before);
        // Clearing the preset the editor way keeps the rest of the map.
        set_client_config_override(&mut client, "stream_preset", Value::Null).unwrap();
        assert_eq!(
            client.extra["config_overrides"],
            json!({"max_bitrate": 20000})
        );
        set_client_config_override(&mut client, "max_bitrate", json!("")).unwrap();
        assert!(!client.extra.contains_key("config_overrides"));
    }

    #[test]
    fn a_preset_on_a_device_without_overrides_creates_the_map() {
        let mut client = device(json!({}));
        assert_eq!(
            set_client_stream_preset(&mut client, "reference").unwrap(),
            "reference"
        );
        assert_eq!(
            client.extra["config_overrides"],
            json!({"stream_preset": "reference"})
        );
    }

    #[test]
    fn null_overrides_in_device_block_inherit_instead_of_erasing() {
        let app = app(json!({
            "config-overrides": {"max_bitrate": 50000, "fec_percentage": 25},
            "device-overrides": {
                "tv": {
                    "config-overrides": {
                        "max_bitrate": null,
                        "packet_pacing": null,
                        "fec_percentage": 15
                    }
                }
            }
        }));
        let resolved = for_device(&app, "tv");
        assert_eq!(
            resolved.extra[CONFIG],
            json!({"max_bitrate": 50000, "fec_percentage": 15})
        );
    }
}
