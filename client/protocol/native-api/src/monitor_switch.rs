//! Live mid-stream monitor switching (`GET /session/displays` and
//! `POST /session/displays/switch`), while the host lists
//! [`crate::feature::MONITOR_SWITCH`].
//!
//! Lists the host's active displays in the same canonical order as the
//! `Ctrl + Alt + Shift + F1`–`F12` shortcut (`\\.\DISPLAY1`, `\\.\DISPLAY2`, ...)
//! and moves the caller's eligible stream between them.
use serde::{Deserialize, Serialize};

/// `GET /session/displays` and `POST /session/displays/switch` response: active displays
/// selectable for live mid-stream monitor switching and the caller's current target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamDisplaysResponse {
    /// Whether the caller's active stream is currently eligible to switch monitors.
    pub eligible: bool,
    /// Display device name currently captured by the stream (e.g. `\\.\DISPLAY1`),
    /// or `None` when not streaming or unknown.
    pub current_display: Option<String>,
    /// Display originally prepared for the stream before any live switch override,
    /// or `None` when not streaming or unknown.
    pub prepared_display: Option<String>,
    /// Active displays in canonical switching order (`index` 1..=N).
    pub displays: Vec<StreamDisplayInfo>,
}

/// One active host display selectable via live mid-stream monitor switching.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamDisplayInfo {
    /// 1-based canonical switching index matching `Ctrl + Alt + Shift + F{index}`.
    pub index: u8,
    /// Windows display device name (e.g. `\\.\DISPLAY1`), passed to [`SwitchDisplayRequest::name`].
    pub name: String,
    /// Human-readable display or adapter label.
    pub friendly_name: String,
    /// Desktop width in pixels (0 when unknown).
    pub width: u32,
    /// Desktop height in pixels (0 when unknown).
    pub height: u32,
    /// Desktop origin X coordinate.
    pub x: i32,
    /// Desktop origin Y coordinate.
    pub y: i32,
    /// Whether this display is the Windows primary monitor.
    pub primary: bool,
    /// Whether this display is the one the caller's stream is currently capturing.
    pub current: bool,
}

/// `POST /session/displays/switch` request body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchDisplayRequest {
    /// Target display device name from [`StreamDisplayInfo::name`] (e.g. `\\.\DISPLAY2`).
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_decodes_fixture_and_ignores_unknown_fields() {
        let resp: StreamDisplaysResponse =
            serde_json::from_str(include_str!("../tests/fixtures/monitor_switch.json")).unwrap();
        assert!(resp.eligible);
        assert_eq!(resp.current_display.as_deref(), Some(r"\\.\DISPLAY1"));
        assert_eq!(resp.prepared_display.as_deref(), Some(r"\\.\DISPLAY1"));
        assert_eq!(resp.displays.len(), 2);
        assert_eq!(resp.displays[0].index, 1);
        assert!(resp.displays[0].primary && resp.displays[0].current);
        assert_eq!(resp.displays[1].index, 2);
        assert!(!resp.displays[1].primary && !resp.displays[1].current);

        let newer: StreamDisplaysResponse = serde_json::from_str(
            r#"{"eligible":true,"current_display":"\\\\.\\DISPLAY2","prepared_display":"\\\\.\\DISPLAY1","future_flag":true,"displays":[{"index":1,"name":"\\\\.\\DISPLAY1","friendly_name":"Monitor 1","width":2560,"height":1440,"x":0,"y":0,"primary":true,"current":false,"refresh_hz":144}]}"#,
        )
        .unwrap();
        assert!(newer.eligible);
        assert_eq!(newer.current_display.as_deref(), Some(r"\\.\DISPLAY2"));
        assert_eq!(newer.displays.len(), 1);
    }

    #[test]
    fn switch_request_rejects_unknown_fields() {
        let ok: SwitchDisplayRequest =
            serde_json::from_str(r#"{"name":"\\\\.\\DISPLAY2"}"#).unwrap();
        assert_eq!(ok.name, r"\\.\DISPLAY2");
        assert!(
            serde_json::from_str::<SwitchDisplayRequest>(
                r#"{"name":"\\\\.\\DISPLAY2","extra":true}"#
            )
            .is_err()
        );
    }
}
