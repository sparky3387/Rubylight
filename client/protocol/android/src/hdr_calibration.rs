//! JNI bridge for Nightjar Android's in-app 3-step HDR display calibration (`NightjarJni.hdrCalibrationCall`).
//!
//! Exposes `nightjar_policy::hdr_calibration` (SMPTE ST 2084 PQ math, 3-step clip pattern levels,
//! fine/coarse stepping, and per-display `CalibrationStore` matching) so Android/TV and Desktop
//! share one exact calibration policy.

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::jstring;
use nightjar_policy::hdr_calibration::{
    CalibrationSession, CalibrationStep, CalibrationStore, HdrCalibrationVolume, LuminanceSample,
    PatternLevels, format_volume_summary, pattern_for,
};
use serde_json::{Value, json};

use crate::native_api;

fn volume_from(req: &Value) -> HdrCalibrationVolume {
    HdrCalibrationVolume {
        min_millinits: req["min_millinits"]
            .as_u64()
            .unwrap_or(5)
            .min(u16::MAX as u64) as u16,
        peak_nits: req["peak_nits"]
            .as_u64()
            .unwrap_or(1000)
            .min(u16::MAX as u64) as u16,
        max_fall_nits: req["max_fall_nits"]
            .as_u64()
            .unwrap_or(400)
            .min(u16::MAX as u64) as u16,
    }
    .normalized()
}

fn volume_json(volume: HdrCalibrationVolume) -> Value {
    let v = volume.normalized();
    json!({
        "min_millinits": v.min_millinits,
        "peak_nits": v.peak_nits,
        "max_fall_nits": v.max_fall_nits,
        "summary": format_volume_summary(v),
    })
}

fn sample_json(s: LuminanceSample) -> Value {
    json!({
        "nits": s.nits,
        "pq": s.pq,
        "pq10": s.pq10,
        "scrgb": s.scrgb,
        "sdr_preview": s.sdr_preview,
    })
}

fn pattern_json(step: CalibrationStep, volume: HdrCalibrationVolume) -> Value {
    let mut session = CalibrationSession::new(Some(volume));
    session.step = step;
    let p: PatternLevels = pattern_for(step, session.volume());
    let (lo, hi) = session.current_bounds();
    json!({
        "step": step.index(),
        "volume": volume_json(session.volume()),
        "current_raw": session.current_raw(),
        "min_raw": lo,
        "max_raw": hi,
        "full_frame": p.full_frame,
        "surround": sample_json(p.surround),
        "outer_patch": sample_json(p.outer_patch),
        "inner_target": sample_json(p.inner_target),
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
    match req.get("op").and_then(Value::as_str) {
        Some("pattern") => {
            let step = CalibrationStep::from_index(req["step"].as_u64().unwrap_or(0) as usize)
                .unwrap_or(CalibrationStep::MinLuminance);
            let vol = volume_from(&req);
            json!({"ok": pattern_json(step, vol)}).to_string()
        }
        Some("step") => {
            let step = CalibrationStep::from_index(req["step"].as_u64().unwrap_or(0) as usize)
                .unwrap_or(CalibrationStep::MinLuminance);
            let mut session = CalibrationSession::new(Some(volume_from(&req)));
            session.step = step;
            let delta = req["delta"].as_i64().unwrap_or(0).clamp(-1000, 1000) as i32;
            let coarse = req["coarse"].as_bool().unwrap_or(false);
            if coarse {
                session.step_coarse(delta);
            } else {
                session.step_fine(delta);
            }
            json!({"ok": pattern_json(step, session.volume())}).to_string()
        }
        Some("set_raw") => {
            let step = CalibrationStep::from_index(req["step"].as_u64().unwrap_or(0) as usize)
                .unwrap_or(CalibrationStep::MinLuminance);
            let mut session = CalibrationSession::new(Some(volume_from(&req)));
            session.step = step;
            let value = req["value"].as_u64().unwrap_or(0).min(u16::MAX as u64) as u16;
            session.set_current_raw(value);
            json!({"ok": pattern_json(step, session.volume())}).to_string()
        }
        Some("reset_step") => {
            let step = CalibrationStep::from_index(req["step"].as_u64().unwrap_or(0) as usize)
                .unwrap_or(CalibrationStep::MinLuminance);
            let mut session = CalibrationSession::new(Some(volume_from(&req)));
            session.step = step;
            session.reset_current();
            json!({"ok": pattern_json(step, session.volume())}).to_string()
        }
        Some("normalize") => json!({"ok": volume_json(volume_from(&req))}).to_string(),
        Some("store_get") => {
            let store = req
                .get("json")
                .and_then(Value::as_str)
                .and_then(CalibrationStore::from_json)
                .unwrap_or_default();
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let found = store.get(display_id).map(volume_json);
            json!({"ok": found}).to_string()
        }
        Some("store_set") => {
            let mut store = req
                .get("json")
                .and_then(Value::as_str)
                .and_then(CalibrationStore::from_json)
                .unwrap_or_default();
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let display_name = req["display_name"].as_str().unwrap_or_default();
            let vol = volume_from(&req);
            let changed = store.set(display_id, display_name, vol);
            json!({"ok": {"saved": changed, "json": store.to_json(), "volume": volume_json(vol)}})
                .to_string()
        }
        Some("store_remove") => {
            let mut store = req
                .get("json")
                .and_then(Value::as_str)
                .and_then(CalibrationStore::from_json)
                .unwrap_or_default();
            let display_id = req["display_id"].as_str().unwrap_or_default();
            let removed = store.remove(display_id);
            json!({"ok": {"removed": removed, "json": store.to_json()}}).to_string()
        }
        _ => json!({"error": "invalid", "message": "unknown hdr_calibration op"}).to_string(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeHdrCalibrationCall(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_step_and_store_round_trip_over_json_bridge() {
        let out: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "step",
                "step": 1,
                "min_millinits": 5,
                "peak_nits": 1000,
                "max_fall_nits": 400,
                "delta": 2,
                "coarse": true,
            })
            .to_string(),
        )))
        .unwrap();
        assert_eq!(out["ok"]["volume"]["peak_nits"], 1200);
        assert_eq!(out["ok"]["full_frame"], false);
        assert!(out["ok"]["inner_target"]["nits"].as_f64().unwrap() > 1200.0);

        let saved: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "store_set",
                "json": "",
                "display_id": "builtin",
                "display_name": "OLED",
                "min_millinits": 0,
                "peak_nits": 1400,
                "max_fall_nits": 380,
            })
            .to_string(),
        )))
        .unwrap();
        let store_json = saved["ok"]["json"].as_str().unwrap();
        let fetched: Value = serde_json::from_str(&call(Some(
            &json!({
                "op": "store_get",
                "json": store_json,
                "display_id": "builtin:2400x1080",
            })
            .to_string(),
        )))
        .unwrap();
        assert_eq!(fetched["ok"]["peak_nits"], 1400);
        assert_eq!(fetched["ok"]["max_fall_nits"], 380);
        assert_eq!(fetched["ok"]["min_millinits"], 0);
    }
}
