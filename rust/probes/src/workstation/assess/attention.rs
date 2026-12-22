//! Evaluate overlapping, session-local desktop queries. These checks never
//! substitute for a delivered input event or a successful privacy watch.

use super::{Value, json};
use crate::{SETTINGS_CONFIRMATIONS, attention::valid_status};

fn side(readings: &Value) -> Option<Value> {
    let pair = readings.as_array()?;
    if pair.len() != SETTINGS_CONFIRMATIONS as usize {
        return None;
    }
    let mut focus = "observed";
    let mut pointer = "observed";
    for sample in pair {
        if sample.as_object()?.len() != 3 || sample["isolation_verified"] != false {
            return None;
        }
        for (field, result) in [("focus", &mut focus), ("pointer", &mut pointer)] {
            let code = sample[field].as_str()?;
            if !valid_status(field, code) {
                return None;
            }
            // Preserve the first refusal. A later successful reading does not
            // repair the missing half of an observation.
            if *result == "observed" {
                *result = code;
            }
        }
    }
    Some(json!({"focus": focus, "pointer": pointer}))
}

pub(super) fn evaluate(link: &Value, worker: &Value) -> Option<Value> {
    let console = side(&link["passive_focus"])?;
    let child = side(&worker["passive_focus"])?;
    let observed = |field: &str| console[field] == "observed" && child[field] == "observed";
    Some(json!({
        "both_focus_samples_local":observed("focus"),
        "both_pointer_samples_local":observed("pointer"),
        "console":console, "child":child, "isolation_verified":false
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assess::{
        assess,
        tests::{ready_desktop, reports, valid_input},
    };

    fn observed() -> (Value, Value) {
        let (mut parent, mut worker) = reports();
        let connection = &mut parent["connection"];
        connection["connected"] = json!(true);
        connection["password_supplied"] = json!(false);
        connection["allow_prompt"] = json!(false);
        connection["tone_requested"] = json!(false);
        let link = &mut connection["consumer_resume"];
        link["action_confirmations"] = json!(0);
        let sample = json!({"focus":"observed","pointer":"observed","isolation_verified":false});
        link["passive_focus"] = json!([sample, sample]);
        worker["passive_focus"] = link["passive_focus"].clone();
        worker["action_watch"] = Value::Null;
        let mut late = ready_desktop();
        late["elapsed_ms"] = json!(11250);
        late["audio_off_watch"] =
            json!({"checks_ms":[10000,10250,10500,10750,11000],"isolation_verified":false});
        late["clipboard_refusal"] = json!("history_enabled");
        let empty = json!({"active_digests":[],"console":{"status":"missing"},"communications":{"status":"missing"}});
        late["default_endpoints"] = json!({"render":empty,"capture":empty});
        worker["late_endpoints"] = late;
        (parent, worker)
    }

    #[test]
    fn history_blocks_actions_but_does_not_hide_passive_session_observations() {
        let (mut parent, mut worker) = observed();
        let report = assess(&parent, &worker).unwrap();
        let passive = &report["passive_focus"];
        assert_eq!(passive["both_focus_samples_local"], true);
        assert_eq!(passive["both_pointer_samples_local"], true);
        assert_eq!(passive["isolation_verified"], false);
        assert_eq!(report["clipboard_refusal"], "history_enabled");
        assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
        assert_eq!(report["isolation_verified"], false);
        assert_eq!(report["input"], "missing");
        assert_eq!(report["action_watch"], "unconfirmed");
        worker["passive_focus"][0]["focus"] = json!("no_foreground");
        let report = assess(&parent, &worker).unwrap();
        assert_eq!(report["passive_focus"]["child"]["focus"], "no_foreground");
        assert_eq!(report["passive_focus"]["both_focus_samples_local"], false);
        assert_eq!(report["passive_focus"]["both_pointer_samples_local"], true);
        parent["connection"]["consumer_resume"]["passive_focus"][1]["pointer"] = json!("changed");
        let report = assess(&parent, &worker).unwrap();
        assert_eq!(report["passive_focus"]["console"]["pointer"], "changed");
        assert_eq!(report["passive_focus"]["both_pointer_samples_local"], false);
    }

    #[test]
    fn both_confirmations_and_both_redacted_reports_are_required() {
        for console in [false, true] {
            for (field, value) in [
                ("focus", json!("private marker")),
                ("pointer", json!("no_focus")),
                ("focus", json!("no_hit")),
                ("isolation_verified", json!(true)),
                ("extra", json!("private marker")),
                ("pointer", Value::Null),
            ] {
                let (mut parent, mut worker) = observed();
                let samples = if console {
                    &mut parent["connection"]["consumer_resume"]["passive_focus"]
                } else {
                    &mut worker["passive_focus"]
                };
                samples[1][field] = value;
                let report = assess(&parent, &worker).unwrap();
                assert!(report["passive_focus"].is_null());
                assert!(!report.to_string().contains("private marker"));
            }
            for n in [0, 1, 3] {
                let (mut parent, mut worker) = observed();
                let samples = if console {
                    &mut parent["connection"]["consumer_resume"]["passive_focus"]
                } else {
                    &mut worker["passive_focus"]
                };
                *samples = Value::Array(vec![samples[0].clone(); n]);
                assert!(assess(&parent, &worker).unwrap()["passive_focus"].is_null());
            }
        }
        for (path, value) in [
            ("/allow_prompt", json!(true)),
            ("/tone_requested", json!(true)),
            ("/consumer_resume/settings_confirmations", json!(1)),
            ("/consumer_resume/action_confirmations", json!(1)),
            ("/consumer_resume/worker_process_pinned", json!(false)),
            ("/silent_console_samples", json!(5)),
        ] {
            let (mut parent, worker) = observed();
            *parent["connection"].pointer_mut(path).unwrap() = value;
            assert!(assess(&parent, &worker).unwrap()["passive_focus"].is_null());
        }
        let (parent, mut worker) = observed();
        worker["late_endpoints"]["audio_off_watch"] = Value::Null;
        assert!(assess(&parent, &worker).unwrap()["passive_focus"].is_null());
    }

    #[test]
    fn a_legacy_exercise_cannot_coexist_with_passive_observations_or_a_privacy_refusal() {
        for legacy in [true, false] {
            for scope in ["child", "console", "history"] {
                let (mut parent, mut worker) = observed();
                let link = &mut parent["connection"]["consumer_resume"];
                link["action_confirmations"] = json!(crate::INPUT_CONFIRMATIONS);
                worker["input"] = valid_input();
                if legacy {
                    worker.as_object_mut().unwrap().remove("action_watch");
                } else {
                    worker["action_watch"] = json!({"version":1,"mode":"audio_off","checks":crate::INPUT_CONFIRMATIONS,"refusal":null,"isolation_verified":false});
                }
                if scope != "child" {
                    worker.as_object_mut().unwrap().remove("passive_focus");
                }
                if scope != "console" {
                    link.as_object_mut().unwrap().remove("passive_focus");
                }
                if scope != "history" {
                    let late = &mut worker["late_endpoints"];
                    late.as_object_mut().unwrap().remove("clipboard_refusal");
                    late["clipboard_watch"] = late["audio_off_watch"].clone();
                }
                let report = assess(&parent, &worker).unwrap();
                assert!(report["passive_focus"].is_null());
                assert_ne!(report["input"], "targeted_window_messages_only");
                assert_eq!(report["action_watch"], "unconfirmed");
            }
        }
    }
}
