//! Offline tests for the worker action-watch attestation contract. Positive
//! action-watch labels require the matching complete exercise and all existing
//! diagnostic prerequisites; legacy reports remain diagnostic-only.

use super::super::action_watch::{Exercise, pair};
use super::tests::{ready_desktop, reports, valid_input, valid_pattern};
use super::*;

const INPUT_CHECKS: u64 = 13;
const PATTERN_CHECKS: u64 = 10;
const MARKER: &str = "sensitive-action-marker";

fn action_watch(checks: u64) -> Value {
    json!({
        "version":1,
        "mode":"audio_off",
        "checks":checks,
        "refusal":null,
        "isolation_verified":false
    })
}

fn ready_late() -> Value {
    let watch = json!({
        "checks_ms":[10000,10250,10500,10750,11000],
        "isolation_verified":false
    });
    let empty = json!({
        "active_digests":[],
        "console":{"status":"missing"},
        "communications":{"status":"missing"}
    });
    let mut late = ready_desktop();
    late["elapsed_ms"] = json!(11250);
    late["audio_off_watch"] = watch.clone();
    late["clipboard_watch"] = watch;
    late["default_endpoints"] = json!({"render":empty.clone(),"capture":empty});
    late
}

fn input_fixture() -> (Value, Value) {
    let (mut parent, mut worker) = reports();
    parent["connection"]["consumer_resume"]["action_confirmations"] = json!(INPUT_CHECKS);
    worker["late_endpoints"] = ready_late();
    worker["input"] = valid_input();
    worker["pattern"] = Value::Null;
    worker["action_watch"] = action_watch(INPUT_CHECKS);
    (parent, worker)
}

fn pattern_fixture() -> (Value, Value) {
    let (mut parent, mut worker) = reports();
    parent["connection"]["consumer_resume"]["action_confirmations"] = json!(PATTERN_CHECKS);
    worker["late_endpoints"] = ready_late();
    worker["input"] = Value::Null;
    worker["pattern"] = valid_pattern();
    worker["action_watch"] = action_watch(PATTERN_CHECKS);
    (parent, worker)
}

fn assert_blocked(parent: &Value, worker: &Value) {
    let report = assess(parent, worker).unwrap();
    assert_eq!(report["action_watch"], "unconfirmed");
    assert_ne!(report["input"], "targeted_window_messages_only");
    assert_ne!(
        report["synthetic_window_after_resume"],
        "captured_and_encoded"
    );
    assert_eq!(report["isolation_verified"], false);
    assert!(!report.to_string().contains(MARKER));
}

fn for_both(mut mutate: impl FnMut(&mut Value, &mut Value)) {
    for (mut parent, mut worker) in [input_fixture(), pattern_fixture()] {
        mutate(&mut parent, &mut worker);
        assert_blocked(&parent, &worker);
    }
}

#[test]
fn watch_reports_follow_the_inventory_threads_sampling_order() {
    for (exercise, (parent, mut worker), expected) in [
        (Exercise::Input, input_fixture(), "observed_during_input"),
        (
            Exercise::Pattern,
            pattern_fixture(),
            "observed_during_capture",
        ),
    ] {
        let (watch, monitor) = pair(exercise);
        let count = parent["connection"]["consumer_resume"]["action_confirmations"]
            .as_u64()
            .unwrap();
        let thread = std::thread::spawn(move || {
            for _ in 0..count {
                watch.confirm(|| Ok(())).unwrap();
            }
            watch.finish()
        });
        monitor.serve(|| Ok(()));
        worker["action_watch"] = thread.join().unwrap();
        worker["late_endpoints"]["audio_off_watch"]["checks_ms"] =
            json!([10010, 10310, 10610, 10910, 11210]);
        for (clipboard, valid) in [
            ([10020, 10320, 10620, 10920, 11220], true),
            // Both series are valid in isolation, but a clipboard sample
            // cannot precede the audio check in the same round.
            ([10020, 10320, 10609, 10920, 11220], false),
            // The pause starts only after the clipboard sample finishes.
            ([10020, 10320, 10661, 10920, 11220], false),
        ] {
            worker["late_endpoints"]["clipboard_watch"]["checks_ms"] = json!(clipboard);
            let report = assess(&parent, &worker).unwrap();
            assert_eq!(report["child_audio_off_observed"], true);
            assert_eq!(report["clipboard_sync_settings"], "observed_disabled");
            if valid {
                assert_eq!(report["action_watch"], expected);
            } else {
                assert_blocked(&parent, &worker);
            }
        }
    }
}

#[test]
fn positive_action_watch_matches_only_the_confirmed_complete_exercise() {
    let (parent, worker) = input_fixture();
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["action_watch"], "observed_during_input");
    assert_eq!(report["input"], "targeted_window_messages_only");
    assert_eq!(report["synthetic_window_after_resume"], "missing");
    assert_eq!(report["child_audio_off_observed"], true);
    assert_eq!(report["clipboard_sync_settings"], "observed_disabled");
    assert_eq!(report["settings_worker_confirmed"], true);
    assert_eq!(report["isolation_verified"], false);

    let (parent, worker) = pattern_fixture();
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["action_watch"], "observed_during_capture");
    assert_eq!(
        report["synthetic_window_after_resume"],
        "captured_and_encoded"
    );
    assert_eq!(report["input"], "missing");
    assert_eq!(report["child_audio_off_observed"], true);
    assert_eq!(report["clipboard_sync_settings"], "observed_disabled");
    assert_eq!(report["settings_worker_confirmed"], true);
    assert_eq!(report["isolation_verified"], false);
}

#[test]
fn absent_action_watch_keeps_legacy_findings_without_attesting() {
    let (parent, mut worker) = input_fixture();
    worker.as_object_mut().unwrap().remove("action_watch");
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["action_watch"], "unconfirmed");
    assert_eq!(report["input"], "targeted_window_messages_only");
    assert_eq!(report["isolation_verified"], false);

    let (parent, mut worker) = pattern_fixture();
    worker.as_object_mut().unwrap().remove("action_watch");
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["action_watch"], "unconfirmed");
    assert_eq!(
        report["synthetic_window_after_resume"],
        "captured_and_encoded"
    );
    assert_eq!(report["isolation_verified"], false);

    let (parent, mut worker) = pattern_fixture();
    worker.as_object_mut().unwrap().remove("action_watch");
    worker["pattern"]["encoding"]["frames_encoded"] = json!(3);
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["action_watch"], "unconfirmed");
    assert_eq!(report["synthetic_window_after_resume"], "capture_only");

    let (parent, mut worker) = input_fixture();
    worker.as_object_mut().unwrap().remove("action_watch");
    worker["late_endpoints"]
        .as_object_mut()
        .unwrap()
        .remove("clipboard_watch");
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
    assert_eq!(report["input"], "targeted_window_messages_only");
    assert_eq!(report["action_watch"], "unconfirmed");
}

#[test]
fn legacy_exercises_cannot_use_an_audio_discovery_run() {
    for label in [super::super::SESSION_WATCH, super::super::MUTED_INVENTORY] {
        for_both(|parent, worker| {
            worker.as_object_mut().unwrap().remove("action_watch");
            let connection = &mut parent["connection"];
            connection["silent_console_samples"] = json!(35);
            connection["silent_console_unchanged"] = json!(true);
            connection["silent_console_watch"] = json!(label);
        });
    }
}

#[test]
fn malformed_or_mismatched_action_watch_blocks_positive_findings() {
    for (parent, mut worker) in [input_fixture(), pattern_fixture()] {
        let checks = worker["action_watch"]["checks"].as_u64().unwrap();
        for bad in [
            Value::Null,
            json!(MARKER),
            json!(true),
            json!(13),
            json!([]),
            json!({"version":1,"mode":"audio_off","checks":checks,"refusal":null}),
            json!({"version":1,"mode":"audio_off","checks":checks,"refusal":null,
                "isolation_verified":false,"extra":"sensitive-action-marker"}),
        ] {
            worker["action_watch"] = bad;
            assert_blocked(&parent, &worker);
        }
        for key in ["version", "mode", "checks", "refusal", "isolation_verified"] {
            worker["action_watch"] = action_watch(checks);
            worker["action_watch"].as_object_mut().unwrap().remove(key);
            assert_blocked(&parent, &worker);
        }
        let mut extra_null = action_watch(checks);
        extra_null["extra"] = Value::Null;
        worker["action_watch"] = extra_null;
        assert_blocked(&parent, &worker);
        for (field, bad) in [
            ("version", json!(false)),
            ("version", json!(2)),
            ("version", json!("1")),
            ("mode", json!("audio_on")),
            ("mode", json!("")),
            ("mode", json!(MARKER)),
            ("mode", Value::Null),
            ("mode", json!(1)),
            ("checks", Value::Null),
            ("checks", json!(0)),
            ("checks", json!("13")),
            ("checks", json!({"value":13})),
            ("isolation_verified", json!(true)),
            ("isolation_verified", Value::Null),
            ("isolation_verified", json!("false")),
            ("refusal", json!(false)),
            ("refusal", json!(0)),
            ("refusal", json!({})),
            ("refusal", json!([])),
            ("refusal", json!(MARKER)),
        ] {
            worker["action_watch"] = action_watch(checks);
            worker["action_watch"][field] = bad;
            assert_blocked(&parent, &worker);
        }
        for count in [0, 1, 9, 10, 11, 12, 13, 14, 21] {
            if count == checks {
                continue;
            }
            worker["action_watch"] = action_watch(count);
            assert_blocked(&parent, &worker);
        }
    }
}

#[test]
fn action_watch_requires_confirmation_audio_off_and_clipboard_prerequisites() {
    for (field, bad) in [
        ("settings_confirmations", json!(1)),
        ("settings_confirmations", json!(3)),
        ("settings_confirmations", Value::Null),
        ("worker_process_pinned", json!(false)),
        ("process_unchanged", json!(false)),
        ("reattached", json!(false)),
        ("active_ticks", json!(7)),
        ("detached_ms", json!(2999)),
    ] {
        for_both(|parent, _| parent["connection"]["consumer_resume"][field] = bad.clone());
    }
    for_both(|_, worker| worker["consumer_resumed"] = json!(false));
    for_both(|_, worker| worker["late_endpoints"]["desktop"]["receives_input"] = json!(false));
    for_both(|parent, _| parent["connection"]["silent_console_samples"] = json!(35));
    for field in ["audio_off_watch", "clipboard_watch", "default_endpoints"] {
        for_both(|_, worker| {
            worker["late_endpoints"]
                .as_object_mut()
                .unwrap()
                .remove(field);
        });
    }
    for field in ["audio_off_watch", "clipboard_watch"] {
        for_both(|_, worker| worker["late_endpoints"][field]["checks_ms"] = json!([10000]));
        for_both(|_, worker| worker["late_endpoints"][field]["isolation_verified"] = json!(true));
        for_both(|_, worker| worker["late_endpoints"][field]["extra"] = json!(MARKER));
    }
    for_both(|_, worker| {
        let watch = worker["late_endpoints"]["audio_off_watch"].clone();
        worker["late_endpoints"]["playback_watch"] = watch;
    });
}

#[test]
fn action_watch_requires_matching_confirmations_and_no_other_action() {
    for count in [
        Value::Null,
        json!(0),
        json!(10),
        json!(12),
        json!(14),
        json!("13"),
    ] {
        let (mut parent, worker) = input_fixture();
        parent["connection"]["consumer_resume"]["action_confirmations"] = count;
        assert_blocked(&parent, &worker);
    }
    for count in [
        Value::Null,
        json!(0),
        json!(9),
        json!(11),
        json!(13),
        json!("10"),
    ] {
        let (mut parent, worker) = pattern_fixture();
        parent["connection"]["consumer_resume"]["action_confirmations"] = count;
        assert_blocked(&parent, &worker);
    }
    let (parent, mut worker) = input_fixture();
    worker["pattern"] = valid_pattern();
    assert_blocked(&parent, &worker);
    let (parent, mut worker) = pattern_fixture();
    worker["input"] = valid_input();
    assert_blocked(&parent, &worker);

    let (parent, mut worker) = input_fixture();
    worker["input"]["delivery"]["pointer_events"] = json!(2);
    assert_blocked(&parent, &worker);
    let (parent, mut worker) = pattern_fixture();
    worker["pattern"]["encoding"]["frames_encoded"] = json!(3);
    assert_blocked(&parent, &worker);
    let (parent, mut worker) = pattern_fixture();
    worker["pattern"]["capture"]["owned_window_verified"] = json!(false);
    assert_blocked(&parent, &worker);
    let (parent, mut worker) = input_fixture();
    worker["input"] = Value::Null;
    assert_blocked(&parent, &worker);
}

#[test]
fn action_watch_and_legacy_refusals_override_apparent_success() {
    for_both(|_, worker| {
        worker["late_endpoints"]["worker_refusal"] = json!(MARKER);
    });
    for_both(|_, worker| worker["late_endpoints"]["worker_refusal"] = Value::Null);
    for_both(|_, worker| {
        worker["late_endpoints"]["clipboard_refusal"] = json!("notification");
    });
    for_both(|_, worker| {
        worker["late_endpoints"]["clipboard_refusal"] = json!(MARKER);
    });
    for_both(|_, worker| worker["action_watch"]["refusal"] = json!("notification"));
    for_both(|_, worker| {
        worker["action_watch"]["refusal"] = json!(MARKER);
    });

    let (parent, mut worker) = input_fixture();
    worker["late_endpoints"]["clipboard_refusal"] = json!("notification");
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["clipboard_refusal"], "notification");
    assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
    assert_eq!(report["action_watch"], "unconfirmed");
    assert_ne!(report["input"], "targeted_window_messages_only");
    assert_eq!(report["isolation_verified"], false);
    assert!(!report.to_string().contains(MARKER));

    let (parent, mut worker) = pattern_fixture();
    worker["late_endpoints"]["clipboard_refusal"] = json!(MARKER);
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["clipboard_refusal"], "unknown");
    assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
    assert_eq!(report["action_watch"], "unconfirmed");
    assert_ne!(
        report["synthetic_window_after_resume"],
        "captured_and_encoded"
    );
    assert_eq!(report["isolation_verified"], false);
    assert!(!report.to_string().contains(MARKER));
}
