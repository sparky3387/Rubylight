//! JNI bridge for Nightjar Android's client-side 3D LUT color calibration (`nightjar#356`).
//!
//! Exposes `nightjar_policy::color_lut` (Adobe `.cube` 1.0 parser, `NJLUT1` binary asset encoder
//! and validator, per-display `ColorLutStore`, and SDR/HDR10/HLG/Dolby Vision slot resolution) so
//! Android/TV and Desktop share one exact implementation.

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JFloatArray, JObjectArray, JString};
use jni::sys::{jbyteArray, jstring};
use nightjar_policy::color_lut::{
    ColorLutStore, DisplayLutEntry, LutKind, LutSlot, ParsedLut, StreamTransfer, parse_cube_bytes,
};
use serde_json::{Value, json};

use crate::bridge;
use crate::native_api;

fn slot_json(slot: &LutSlot) -> Value {
    json!({
        "file_id": slot.file_id,
        "label": slot.label,
        "size": slot.size,
        "enabled": slot.enabled,
    })
}

fn entry_json(entry: &DisplayLutEntry) -> Value {
    json!({
        "display_id": entry.display_id,
        "display_name": entry.display_name,
        "sdr": entry.sdr.as_ref().map(slot_json),
        "hdr": entry.hdr.as_ref().map(slot_json),
    })
}

pub fn call(request: Option<&str>) -> String {
    let Some(request) = request else {
        return json!({"error": "invalid", "message": "request is null"}).to_string();
    };
    let req: Value = match serde_json::from_str(request) {
        Ok(v) => v,
        Err(e) => return json!({"error": "json", "message": e.to_string()}).to_string(),
    };
    // Strictly distinguish empty/missing index from corrupt or newer-version index so
    // mutating ops NEVER overwrite an unreadable store or garbage-collect its referenced assets.
    let parse_store_strict = |req: &Value| -> Result<ColorLutStore, &'static str> {
        let Some(raw) = req.get("json").and_then(Value::as_str) else {
            return Ok(ColorLutStore::default());
        };
        if raw.trim().is_empty() {
            return Ok(ColorLutStore::default());
        }
        ColorLutStore::from_json_strict(raw)
            .ok_or("stored 3D LUT index is unreadable or from a newer version")
    };
    let parse_store_readonly = |req: &Value| {
        let Some(raw) = req.get("json").and_then(Value::as_str) else {
            return ColorLutStore::default();
        };
        if raw.trim().is_empty() {
            return ColorLutStore::default();
        }
        ColorLutStore::from_json(raw).unwrap_or_default()
    };

    match req.get("op").and_then(Value::as_str) {
        Some("store_get") => {
            let store = parse_store_readonly(&req);
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let resolved = store.resolve_display(display_id).map(|(entry, key, fb)| {
                json!({
                    "matched_key": key,
                    "is_fallback": fb,
                    "entry": entry_json(entry),
                })
            });
            json!({"ok": resolved}).to_string()
        }
        Some("store_resolve_active") => {
            let store = parse_store_readonly(&req);
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let output_is_hdr = req["output_is_hdr"].as_bool().unwrap_or(false);
            let transfer = req["transfer"]
                .as_str()
                .and_then(StreamTransfer::parse)
                .unwrap_or(StreamTransfer::Sdr);
            let (decision, slot) = store.resolve_active(display_id, output_is_hdr, transfer);
            json!({
                "ok": {
                    "decision": decision.as_str(),
                    "slot": slot.map(slot_json),
                }
            })
            .to_string()
        }
        Some("store_set_slot") => {
            let mut store = match parse_store_strict(&req) {
                Ok(s) => s,
                Err(msg) => {
                    return json!({"error": "store_unreadable", "message": msg}).to_string();
                }
            };
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let display_name = req["display_name"].as_str().unwrap_or_default();
            let Some(kind) = req["kind"].as_str().and_then(LutKind::parse) else {
                return json!({"error": "invalid", "message": "invalid lut kind"}).to_string();
            };
            let file_id = req["file_id"].as_str().unwrap_or_default();
            let label = req["label"].as_str().unwrap_or_default();
            let size = req["size"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32;
            let enabled = req["enabled"].as_bool().unwrap_or(true);
            let Some(slot) = LutSlot::new(file_id, label, size, enabled) else {
                return json!({"error": "invalid", "message": "invalid lut slot metadata"})
                    .to_string();
            };
            let canonical_slot = slot_json(&slot);
            let saved = store.set_slot(display_id, display_name, kind, slot);
            let refs = store.referenced_file_ids();
            json!({
                "ok": {
                    "saved": saved,
                    "slot": canonical_slot,
                    "json": store.to_json(),
                    "referenced_ids": refs,
                }
            })
            .to_string()
        }
        Some("store_set_enabled") => {
            let mut store = match parse_store_strict(&req) {
                Ok(s) => s,
                Err(msg) => {
                    return json!({"error": "store_unreadable", "message": msg}).to_string();
                }
            };
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let Some(kind) = req["kind"].as_str().and_then(LutKind::parse) else {
                return json!({"error": "invalid", "message": "invalid lut kind"}).to_string();
            };
            let enabled = req["enabled"].as_bool().unwrap_or(false);
            let saved = store.set_enabled(display_id, kind, enabled);
            json!({
                "ok": {
                    "saved": saved,
                    "json": store.to_json(),
                }
            })
            .to_string()
        }
        Some("store_remove_slot") => {
            let mut store = match parse_store_strict(&req) {
                Ok(s) => s,
                Err(msg) => {
                    return json!({"error": "store_unreadable", "message": msg}).to_string();
                }
            };
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let Some(kind) = req["kind"].as_str().and_then(LutKind::parse) else {
                return json!({"error": "invalid", "message": "invalid lut kind"}).to_string();
            };
            let removed = store.remove_slot(display_id, kind);
            let refs = store.referenced_file_ids();
            json!({
                "ok": {
                    "removed": removed,
                    "json": store.to_json(),
                    "referenced_ids": refs,
                }
            })
            .to_string()
        }
        Some("store_referenced_ids") => {
            let store = match parse_store_strict(&req) {
                Ok(s) => s,
                Err(msg) => {
                    return json!({"error": "store_unreadable", "message": msg}).to_string();
                }
            };
            json!({"ok": store.referenced_file_ids()}).to_string()
        }
        _ => json!({"error": "invalid", "message": "unknown color_lut op"}).to_string(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeColorLutCall(
    mut env: JNIEnv,
    _: JClass,
    request: JString,
) -> jstring {
    let request = native_api::string(&mut env, &request);
    let reply = call(request.as_deref());
    match env.new_string(reply) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Compiles raw Adobe `.cube` UTF-8 bytes into an `NJLUT1` binary asset byte array.
///
/// `meta_out` is a `String[3]` where:
/// - `[0]`: error message on failure, or `null` on success
/// - `[1]`: parsed `TITLE` (or `null` if absent)
/// - `[2]`: grid size as decimal string (e.g. `"33"`)
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeColorLutCompileCube(
    mut env: JNIEnv,
    _: JClass,
    cube_bytes: JByteArray,
    meta_out: JObjectArray,
) -> jbyteArray {
    let set_meta = |env: &mut JNIEnv, idx: i32, text: Option<&str>| {
        if meta_out.is_null() {
            return;
        }
        match text {
            Some(s) => {
                if let Ok(js) = env.new_string(s) {
                    let _ = env.set_object_array_element(&meta_out, idx, js);
                }
            }
            None => {
                let _ = env.set_object_array_element(&meta_out, idx, jni::objects::JObject::null());
            }
        }
    };

    let Some(bytes) = bridge::byte_array_vec(&env, &cube_bytes) else {
        set_meta(&mut env, 0, Some("Missing LUT file data"));
        return std::ptr::null_mut();
    };
    match parse_cube_bytes(&bytes) {
        Ok(parsed) => {
            let njlut = parsed.to_njlut_bytes();
            set_meta(&mut env, 0, None);
            set_meta(&mut env, 1, parsed.title.as_deref());
            set_meta(&mut env, 2, Some(&parsed.size.to_string()));
            match env.byte_array_from_slice(&njlut) {
                Ok(arr) => arr.into_raw(),
                Err(_) => {
                    set_meta(&mut env, 0, Some("Failed to allocate LUT buffer"));
                    std::ptr::null_mut()
                }
            }
        }
        Err(err) => {
            let msg = err.to_string();
            set_meta(&mut env, 0, Some(&msg));
            set_meta(&mut env, 1, None);
            set_meta(&mut env, 2, None);
            std::ptr::null_mut()
        }
    }
}

/// Validates and decodes an `NJLUT1` binary asset byte array for GPU upload.
///
/// Writes 7 floats to `header_out`: `[size, domainMinR, domainMinG, domainMinB, domainMaxR,
/// domainMaxG, domainMaxB]` and returns the tightly packed `RGBA16F` payload bytes, or `null`
/// if validation fails.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeColorLutDecodeNjlut(
    env: JNIEnv,
    _: JClass,
    njlut_bytes: JByteArray,
    header_out: JFloatArray,
) -> jbyteArray {
    let Some(bytes) = bridge::byte_array_vec(&env, &njlut_bytes) else {
        return std::ptr::null_mut();
    };
    let Ok(parsed) = ParsedLut::from_njlut_bytes(&bytes) else {
        return std::ptr::null_mut();
    };
    let header = [
        parsed.size as f32,
        parsed.domain_min[0],
        parsed.domain_min[1],
        parsed.domain_min[2],
        parsed.domain_max[0],
        parsed.domain_max[1],
        parsed.domain_max[2],
    ];
    if !bridge::write_floats(&env, &header_out, &header) {
        return std::ptr::null_mut();
    }
    match env.byte_array_from_slice(&parsed.rgba16f) {
        Ok(arr) => arr.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_bridge_round_trips_store_and_slot_resolution() {
        let id = "0123456789abcdef0123456789abcdef";
        let set_reply: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "store_set_slot",
                "json": "",
                "display_id": "builtin",
                "display_name": "Built-in OLED",
                "kind": "hdr",
                "file_id": id,
                "label": "calibrated-hdr10.cube",
                "size": 33,
                "enabled": true,
            })
            .to_string(),
        )))
        .unwrap();
        assert_eq!(set_reply["ok"]["saved"], true);
        let store_json = set_reply["ok"]["json"].as_str().unwrap();

        let active_pq: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "store_resolve_active",
                "json": store_json,
                "display_id": "builtin:2400x1080",
                "output_is_hdr": true,
                "transfer": "pq",
            })
            .to_string(),
        )))
        .unwrap();
        assert_eq!(active_pq["ok"]["decision"], "apply_hdr");
        assert_eq!(active_pq["ok"]["slot"]["file_id"], id);

        let active_dv: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "store_resolve_active",
                "json": store_json,
                "display_id": "builtin:2400x1080",
                "output_is_hdr": true,
                "transfer": "dolby_vision",
            })
            .to_string(),
        )))
        .unwrap();
        assert_eq!(active_dv["ok"]["decision"], "bypass_dolby_vision");
        assert!(active_dv["ok"]["slot"].is_null());

        let rem: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "store_remove_slot",
                "json": store_json,
                "display_id": "builtin:2400x1080",
                "kind": "hdr",
            })
            .to_string(),
        )))
        .unwrap();
        // Removing a panel-specific foldable slot must NOT remove generic builtin!
        assert_eq!(rem["ok"]["removed"], false);
    }
}
