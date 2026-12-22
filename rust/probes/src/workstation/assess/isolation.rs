//! Evaluate both sides of the same controlled experiment. Reports contain
//! fixed labels only, never clipboard bytes, window identities or user input.

use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Input,
    Clipboard,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Input => "interactive-input",
            Self::Clipboard => "clipboard-markers",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        [Self::Input, Self::Clipboard]
            .into_iter()
            .find(|mode| text == mode.name())
    }

    fn expected(self, console: bool) -> Value {
        match self {
            Self::Input => {
                let (modifier, key, path) = if console {
                    ("shift", "f23", "east")
                } else {
                    ("ctrl", "f24", "west")
                };
                json!({
                    "key":key, "modifier":modifier, "path":path,
                    "events":["hold","down","up","focus_out","release","focus_back",
                        "move1","move2","move3","left_down","left_up","hold",
                        "disconnect_release","down","up"],
                    "foreign_events":0, "foreground_lost":false, "released":true,
                    "visible":true, "cursor_restored":true
                })
            }
            Self::Clipboard => {
                // Both initial boards empty. Console publishes first. The
                // child keeps its marker through detach and clears last.
                let local = if console { "console" } else { "child" };
                json!({
                    "history":false,"roaming":false,"redirection":false,
                    "before":["empty",if console {local} else {"empty"},local,local],
                    "detached":[local,local,local],
                    "resumed":[local,local,if console {"empty"} else {local},"empty","empty"],
                    "foreign_samples":0,"cleared_owned_marker":true
                })
            }
        }
    }
}

pub(super) fn evaluate(link: &Value, worker: &Value) -> Option<Mode> {
    let console = &link["paired_trial"];
    let child = &worker["paired_trial"];
    let mode = Mode::parse(console["mode"].as_str()?)?;
    let id = console["attachment"].as_str()?;
    if !crate::valid_link_id(id) || id == link["run_id"] {
        return None;
    }
    for (side, local) in [(console, true), (child, false)] {
        let gap = side["detached_ms"].as_u64()?;
        if !(750..=5000).contains(&gap)
            || *side
                != json!({
                    "version":1,"mode":mode.name(),"side":if local {"console"} else {"child"},
                    "attachment":id,"detached_ms":gap,"reconnected":true,
                    "evidence":mode.expected(local),"isolation_verified":false
                })
        {
            return None;
        }
    }
    Some(mode)
}

pub(super) fn finding(requested: bool, result: Option<Mode>, mode: Mode) -> &'static str {
    match result {
        Some(found) if found == mode => match mode {
            Mode::Input => "marked_events_local_and_released",
            Mode::Clipboard => "markers_local_through_reconnect",
        },
        None if requested => "unconfirmed",
        _ => "not_requested",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assess::{
        read,
        tests::{ready_desktop, reports},
    };

    fn pair(mode: Mode) -> (Value, Value) {
        let (mut parent, mut worker) = reports();
        let connection = &mut parent["connection"];
        for (field, flag) in [
            ("connected", true),
            ("password_supplied", false),
            ("allow_prompt", false),
            ("tone_requested", false),
            ("interruption_requested", false),
        ] {
            connection[field] = json!(flag);
        }
        let link = &mut connection["consumer_resume"];
        link["action_confirmations"] = json!(2);
        let mut late = ready_desktop();
        let watch = json!({"checks_ms":[10000,10250,10500,10750,11000],"isolation_verified":false});
        late["elapsed_ms"] = json!(11250);
        late["audio_off_watch"] = watch.clone();
        late["clipboard_watch"] = watch;
        let empty = json!({"active_digests":[],"console":{"status":"missing"},"communications":{"status":"missing"}});
        late["default_endpoints"] = json!({"render":empty,"capture":empty});
        worker["late_endpoints"] = late;
        for key in ["passive_focus", "interrupted_playback", "render_retirement"] {
            worker[key] = Value::Null;
        }
        worker["action_watch"] = json!({"version":1,"mode":"audio_off","checks":2,
            "refusal":null,"isolation_verified":false});
        for (side, local) in [(link, true), (&mut worker, false)] {
            side["paired_trial"] = json!({
                "version":1,"mode":mode.name(),"side":if local {"console"} else {"child"},
                "attachment":"aa777777-1111-2222-3333-444455556666","detached_ms":800,
                "reconnected":true,"evidence":mode.expected(local),"isolation_verified":false
            });
        }
        (parent, worker)
    }

    fn result(parent: &Value, worker: &Value) -> Value {
        let report = read(format!("{parent}\n{worker}").as_bytes()).unwrap();
        assert_eq!(report["isolation_verified"], false);
        assert!(!report.to_string().contains("secret-marker"));
        report
    }

    #[test]
    fn unchanged_settings_only_cover_the_paired_input_windows() {
        for mode in [Mode::Input, Mode::Clipboard] {
            let (p, mut w) = pair(mode);
            let late = w["late_endpoints"].as_object_mut().unwrap();
            let settings = late.remove("clipboard_watch").unwrap();
            late.insert("input_settings_watch".into(), settings.clone());
            assert_eq!(result(&p, &w)["interactive_input"], "unconfirmed");
            w["action_watch"]["mode"] = json!("audio_off_settings_unchanged");
            let report = result(&p, &w);
            assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
            assert_eq!(
                report["interactive_input"] == "marked_events_local_and_released",
                mode == Mode::Input
            );
            assert_ne!(
                report["clipboard_markers"],
                "markers_local_through_reconnect"
            );
            for (key, bad) in [
                ("clipboard_watch", settings),
                ("clipboard_refusal", json!("notification")),
                ("input_settings_watch", Value::Null),
                ("audio_off_watch", Value::Null),
            ] {
                let mut other = w.clone();
                other["late_endpoints"][key] = bad;
                let report = result(&p, &other);
                assert_eq!(report["interactive_input"], "unconfirmed");
                assert_eq!(report["clipboard_markers"], "unconfirmed");
                assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
            }
        }
    }

    #[test]
    fn both_live_windows_require_exact_order_focus_and_release() {
        let (p, w) = pair(Mode::Input);
        assert_eq!(
            result(&p, &w)["interactive_input"],
            "marked_events_local_and_released"
        );
        for (field, value) in [
            ("released", json!(false)),
            ("foreign_events", json!(1)),
            ("foreground_lost", json!(true)),
            ("visible", json!(false)),
            ("path", json!("secret-marker")),
            ("cursor_restored", json!(false)),
        ] {
            for console in [false, true] {
                let (mut p, mut w) = pair(Mode::Input);
                let side = if console {
                    &mut p["connection"]["consumer_resume"]
                } else {
                    &mut w
                };
                side["paired_trial"]["evidence"][field] = value.clone();
                assert_eq!(result(&p, &w)["interactive_input"], "unconfirmed");
            }
        }
        for i in 0..15 {
            let (p, mut w) = pair(Mode::Input);
            w["paired_trial"]["evidence"]["events"]
                .as_array_mut()
                .unwrap()
                .remove(i);
            assert_eq!(result(&p, &w)["interactive_input"], "unconfirmed");
        }
    }

    #[test]
    fn reject_leaks_in_either_direction_and_each_phase() {
        let (p, w) = pair(Mode::Clipboard);
        assert_eq!(
            result(&p, &w)["clipboard_markers"],
            "markers_local_through_reconnect"
        );
        for console in [false, true] {
            for phase in ["before", "detached", "resumed"] {
                let (mut p, mut w) = pair(Mode::Clipboard);
                let side = if console {
                    &mut p["connection"]["consumer_resume"]
                } else {
                    &mut w
                };
                side["paired_trial"]["evidence"][phase][1] =
                    json!(if console { "child" } else { "console" });
                assert_eq!(result(&p, &w)["clipboard_markers"], "unconfirmed");
            }
        }
    }

    #[test]
    fn refuse_history_roaming_unknown_redirection_or_failed_cleanup() {
        for console in [false, true] {
            for field in [
                "history",
                "roaming",
                "redirection",
                "cleared_owned_marker",
                "foreign_samples",
            ] {
                for bad in [
                    Value::Null,
                    json!("unknown"),
                    json!(field != "cleared_owned_marker"),
                ] {
                    let (mut p, mut w) = pair(Mode::Clipboard);
                    let side = if console {
                        &mut p["connection"]["consumer_resume"]
                    } else {
                        &mut w
                    };
                    side["paired_trial"]["evidence"][field] = bad;
                    assert_eq!(result(&p, &w)["clipboard_markers"], "unconfirmed");
                }
            }
        }
        for refusal in [
            "history_enabled",
            "roaming_enabled",
            "settings_query_unavailable",
        ] {
            let (p, mut w) = pair(Mode::Clipboard);
            w["late_endpoints"]["clipboard_refusal"] = json!(refusal);
            assert_eq!(result(&p, &w)["clipboard_markers"], "unconfirmed");
        }
    }

    #[test]
    fn incomplete_mixed_or_replayed_observations_cannot_pass() {
        for mode in [Mode::Input, Mode::Clipboard] {
            let (p, w) = pair(mode);
            for (field, bad) in [
                ("attachment", json!("11111111-2222-3333-4444-666677778888")),
                ("side", json!("console")),
                ("reconnected", json!(false)),
                ("detached_ms", json!(100)),
                ("isolation_verified", json!(true)),
            ] {
                let mut other = w.clone();
                other["paired_trial"][field] = bad;
                let output = result(&p, &other);
                assert_eq!(output["interactive_input"], "unconfirmed");
                assert_eq!(output["clipboard_markers"], "unconfirmed");
            }
            for field in [
                "late_endpoints",
                "action_watch",
                "paired_trial",
                "disconnected_ms",
            ] {
                let mut other = w.clone();
                other[field] = Value::Null;
                assert_eq!(result(&p, &other)["interactive_input"], "unconfirmed");
            }
        }
    }
}
