//! A separately watched interval can qualify only the pinned startup default.
//! All samples and device identities here are synthetic.

use super::super::{SPEAKER_PROPERTIES, SPEAKER_WATCH, compare::endpoint_digest};
use super::tests::{ready_desktop, reports};
use super::*;

const OBSERVED: &str = "observed_during_silent_playback";
const MARKER: &str = "private-interval-marker";
const VERIFIED: &str = "verified_with_benign_startup_volume_apo";
const WARNING: &str = "unconfirmed_output_property_change";

fn playback(startup_change: bool) -> (Value, Value) {
    let (mut parent, mut worker) = reports();
    let connection = &mut parent["connection"];
    connection["connected"] = json!(true);
    connection["allow_prompt"] = json!(false);
    connection["password_supplied"] = json!(false);
    connection["tone_requested"] = json!(false);
    connection["consumer_resume"]["action_confirmations"] = json!(0);
    connection["silent_console_samples"] = json!(68);
    connection["silent_console_watch"] = json!(SPEAKER_WATCH);
    connection["speaker_startup_events"] = json!(0);
    connection["speaker_route"] = json!("provider_active");
    connection["speaker_counts"] = json!([1, 1, 5]);
    connection["speaker_interval"] = json!({
        "version":1, "independent_watch":true, "opened_ms":13250, "published_ms":15300,
        "first_confirmation_ms":25800, "second_confirmation_ms":28900,
        "disconnect_ms":35400, "cleanup_ms":45400, "observed_ms":45500,
        "samples":6, "active_samples":3
    });
    connection["speaker_property_changes"] = Value::Null;
    connection["speaker_property_timing"] = Value::Null;
    if startup_change {
        connection["silent_console_watch"] = json!(SPEAKER_PROPERTIES);
        connection["speaker_property_changes"] =
            json!({"pinned":["unknown"],"other":[],"unknown":[]});
        connection["speaker_property_timing"] = json!({
            "first_ms":11980, "last_ms":12040, "tone_permit_ms":null,
            "first_confirmation_ms":25800, "second_confirmation_ms":28900,
            "disconnect_ms":35400, "cleanup_ms":45400, "observed_ms":45501
        });
    }

    let absent = json!({"console":{"status":"missing"},"communications":{"status":"missing"},"active_digests":[]});
    let output = |id: &str| {
        let digest = endpoint_digest(id);
        let role = json!({"status":"ok","digest":digest});
        json!({"console":role,"communications":role,"active_digests":[digest]})
    };
    connection["console_endpoints"]["default_endpoints"] =
        json!({"render":output("console"),"capture":absent});
    let child = json!({"render":output("child"),"capture":absent});
    worker["early_endpoints"]["default_endpoints"] = child.clone();
    worker["disconnected_endpoints"]["default_endpoints"] =
        json!({"render":absent,"capture":absent});
    worker["action_watch"] = Value::Null;
    let mut late = ready_desktop();
    late["elapsed_ms"] = json!(13300);
    late["default_endpoints"] = child;
    late["speaker_silence"] = json!(true);
    late["playback_watch"] = json!({
        "checks_ms":[12000,12250,12500,12750,13000], "isolation_verified":false
    });
    worker["late_endpoints"] = late;
    (parent, worker)
}

#[track_caller]
fn check(parent: &Value, worker: &Value, expected: &str) -> Value {
    let report = assess(parent, worker).unwrap();
    assert_eq!(report["speaker_interval"], expected);
    assert_eq!(report["isolation_verified"], false);
    let text = report.to_string();
    assert!(!text.contains(MARKER) && !text.contains("sha256:"));
    report
}

#[test]
fn interruption_requires_an_active_cutoff_and_cannot_pass_as_a_drain() {
    for label in [None, Some("unknown"), Some("volume_apo_default")] {
        let changed = label.is_some();
        let (mut parent, mut worker) = playback(changed);
        let connection = &mut parent["connection"];
        if let Some(label) = label {
            connection["speaker_property_changes"]["pinned"] = json!([label]);
        }
        connection["interruption_requested"] = json!(true);
        connection["console_endpoints"]["default_endpoints"]["render"]["active_digests"]
            .as_array_mut()
            .unwrap()
            .push(json!(endpoint_digest("physical")));
        connection["output_controls"] = json!({
            "version":2,"per_channel":true,"checks":69,"outputs":2,"selected":"unchanged","other":"unchanged",
            "isolation_verified":false
        });
        for key in ["speaker_interval", "speaker_property_timing"] {
            if connection[key].is_object() {
                connection[key]["second_confirmation_ms"] = json!(26900);
                connection[key]["disconnect_ms"] = json!(27020);
            }
        }
        let late = worker["late_endpoints"].as_object_mut().unwrap();
        late.remove("playback_watch");
        late.remove("speaker_silence");
        late.insert("elapsed_ms".into(), json!(11410));
        worker["render_retirement"] = Value::Null;
        worker["interrupted_playback"] = json!({
            "version":1,"notified":true,"refusals":2,"audio_off":true,"started_ms":10310,
            "offered_ms":11160,"last_write_ms":11505,"stopped_ms":11515,
            "isolation_verified":false
        });
        let report = check(&parent, &worker, "unconfirmed");
        assert_eq!(
            report["interrupted_playback"],
            json!({
                "status":"stopped_during_silent_playback","last_write_to_stop_ms":10,
                "confirmation_to_stop_ms":105,"isolation_verified":false
            })
        );
        assert_eq!(report["speaker_silence_drained"], false);
        assert_eq!(report["output_controls"]["per_channel"], true);
        assert_eq!(report["render_retirement"], "unconfirmed");
        let mut legacy = parent.clone();
        let controls = &mut legacy["connection"]["output_controls"];
        controls["version"] = json!(1);
        controls.as_object_mut().unwrap().remove("per_channel");
        let old = check(&legacy, &worker, "unconfirmed");
        assert_eq!(old["output_controls"]["per_channel"], false);
        assert_eq!(
            old["interrupted_playback"].is_null(),
            label == Some("volume_apo_default")
        );
        if let Some(label) = label {
            assert_eq!(report["speaker_property_changes"]["pinned"], json!([label]));
            assert_eq!(
                report["silent_audio"],
                if label == "volume_apo_default" {
                    VERIFIED
                } else {
                    WARNING
                }
            );
            assert_eq!(old["silent_audio"], WARNING);
        }
        for (field, invalid) in [
            ("version", json!(2)),
            ("notified", json!(false)),
            ("refusals", json!(1)),
            ("audio_off", json!(false)),
            ("started_ms", json!(9999)),
            ("offered_ms", json!(11159)),
            ("last_write_ms", json!(11410)),
            ("stopped_ms", json!(11756)),
            ("isolation_verified", json!(true)),
            (MARKER, json!(MARKER)),
        ] {
            let mut bad = worker.clone();
            bad["interrupted_playback"][field] = invalid;
            assert!(check(&parent, &bad, "unconfirmed")["interrupted_playback"].is_null());
        }
        for (path, invalid) in [
            ("/interruption_requested", json!(false)),
            ("/tone_requested", json!(true)),
            ("/consumer_resume/settings_confirmations", json!(1)),
            ("/consumer_resume/action_confirmations", json!(1)),
            ("/speaker_interval/active_samples", json!(1)),
            ("/speaker_interval/samples", json!(13)),
            ("/speaker_interval/disconnect_ms", json!(27500)),
            ("/output_controls/selected", json!("notified")),
            ("/output_controls/other", json!("changed")),
            ("/output_controls/version", json!(1)),
            ("/output_controls/per_channel", json!(false)),
            ("/output_controls/per_channel", json!(MARKER)),
            ("/allow_prompt", json!(true)),
        ] {
            let mut bad = parent.clone();
            *bad["connection"].pointer_mut(path).unwrap() = invalid;
            let result = check(&bad, &worker, "unconfirmed");
            assert!(result["interrupted_playback"].is_null());
            assert_ne!(result["silent_audio"], VERIFIED);
        }
        worker["late_endpoints"]["speaker_silence"] = json!(true);
        let result = check(&parent, &worker, "unconfirmed");
        assert!(result["interrupted_playback"].is_null());
        assert_eq!(result["speaker_silence_drained"], false);
    }
}

fn startup(tone: bool) -> (Value, Value) {
    let (mut parent, mut worker) = playback(true);
    let connection = &mut parent["connection"];
    connection["interruption_requested"] = json!(false);
    connection["speaker_property_changes"]["pinned"] = json!(["volume_apo_default"]);
    connection["console_endpoints"]["default_endpoints"]["render"]["active_digests"]
        .as_array_mut()
        .unwrap()
        .push(json!(endpoint_digest("physical")));
    connection["output_controls"] = json!({
        "version":2,"per_channel":true,"checks":69,"outputs":2,
        "selected":"unchanged","other":"unchanged","isolation_verified":false
    });
    if tone {
        connection["tone_requested"] = json!(true);
        connection["consumer_resume"]["output_meters"] =
            super::tests::pulse_report(3400..=3700, 0.005, 0.);
        connection["speaker_property_timing"]["tone_permit_ms"] = json!(29100);
        for field in ["speaker_property_timing", "speaker_interval"] {
            connection[field]["second_confirmation_ms"] = json!(32000);
            connection[field]["disconnect_ms"] = json!(41500);
        }
        let late = &mut worker["late_endpoints"];
        late.as_object_mut().unwrap().remove("speaker_silence");
        late["speaker_tone"] = json!(true);
        late["tone_start_ms"] = json!(3300);
    }
    (parent, worker)
}

#[test]
fn startup_default_needs_the_entire_strict_watch_and_unchanged_channel_controls() {
    for (tone, key) in [(false, "silent_audio"), (true, "tone_route")] {
        let (parent, worker) = startup(tone);
        let report = assess(&parent, &worker).unwrap();
        assert_eq!(report[key], VERIFIED);
        assert_eq!(report["isolation_verified"], false);
        assert_eq!(
            report["speaker_property_changes"],
            parent["connection"]["speaker_property_changes"]
        );
        assert_eq!(report["output_controls"]["per_channel"], true);
        for (path, bad) in [
            ("/speaker_interval", Value::Null),
            ("/speaker_interval/independent_watch", json!(false)),
            ("/speaker_interval/active_samples", json!(1)),
            ("/speaker_interval/cleanup_ms", json!(45399)),
            ("/speaker_property_timing", Value::Null),
            ("/speaker_property_timing/last_ms", json!(13250)),
            ("/speaker_property_timing/last_ms", json!(13251)),
            ("/speaker_property_timing/last_ms", json!(29100)),
            ("/speaker_property_timing/last_ms", json!(45401)),
            ("/speaker_property_timing/observed_ms", json!(45499)),
            ("/speaker_property_changes/pinned", json!([])),
            ("/speaker_property_changes/pinned", json!(["unknown"])),
            (
                "/speaker_property_changes/pinned",
                json!(["volume_apo_default", "volume_apo_default"]),
            ),
            (
                "/speaker_property_changes/other",
                json!(["volume_apo_default"]),
            ),
            (
                "/speaker_property_changes/unknown",
                json!(["volume_apo_default"]),
            ),
            ("/output_controls", Value::Null),
            ("/output_controls/outputs", json!(3)),
            ("/output_controls/checks", json!(68)),
            ("/output_controls/per_channel", json!(false)),
            ("/output_controls/version", json!(1)),
            ("/output_controls/isolation_verified", json!(true)),
        ] {
            let mut changed = parent.clone();
            *changed["connection"].pointer_mut(path).unwrap() = bad;
            assert_eq!(assess(&changed, &worker).unwrap()[key], WARNING, "{path}");
        }
        for category in ["format", "routing", "name", "other", "unknown", MARKER] {
            let mut changed = parent.clone();
            changed["connection"]["speaker_property_changes"]["pinned"] =
                json!(["volume_apo_default", category]);
            assert_eq!(assess(&changed, &worker).unwrap()[key], WARNING);
        }
        for group in ["selected", "other"] {
            for status in ["changed", "notified", "unknown", MARKER] {
                let mut changed = parent.clone();
                changed["connection"]["output_controls"][group] = json!(status);
                assert_eq!(assess(&changed, &worker).unwrap()[key], WARNING);
            }
        }
        let mut stale = worker.clone();
        stale["disconnected_ticks"] = json!(8);
        assert_ne!(assess(&parent, &stale).unwrap()[key], VERIFIED);
    }
}

#[test]
fn tone_meter_never_replaces_the_control_watch_or_a_strict_permit_boundary() {
    let (mut parent, worker) = startup(true);
    for grant in [Value::Null, json!(25800), json!(32000), json!(29100)] {
        let c = &mut parent["connection"];
        c["speaker_property_timing"]["tone_permit_ms"] = grant.clone();
        let report = assess(&parent, &worker).unwrap();
        assert_eq!(
            report["tone_route"],
            if grant == 29100 { VERIFIED } else { WARNING }
        );
    }
    let mut leak = parent.clone();
    leak["connection"]["consumer_resume"]["output_meters"]["other_peak"] = json!(0.001);
    assert_eq!(assess(&leak, &worker).unwrap()["tone_route"], WARNING);
    parent["connection"]["speaker_interval"] = Value::Null;
    parent["connection"]["output_controls"] = Value::Null;
    let report = assess(&parent, &worker).unwrap();
    assert_eq!(report["tone_route"], WARNING);
    assert_eq!(report["output_meter"], "peak_on_virtual_output_only");
}

#[test]
fn teardown_and_volume_require_their_own_evidence_and_never_clear_a_warning() {
    let (mut parent, mut worker) = playback(true);
    let connection = &mut parent["connection"];
    connection["console_endpoints"]["default_endpoints"]["render"]["active_digests"]
        .as_array_mut()
        .unwrap()
        .push(json!(endpoint_digest("physical")));
    connection["output_controls"] = json!({
        "version":1,"checks":69,"outputs":2,"selected":"notified","other":"unchanged",
        "isolation_verified":false
    });
    worker["render_retirement"] = json!({
        "version":1,"notified":true,"refusals":2,"audio_off":true,"isolation_verified":false
    });
    let result = check(&parent, &worker, OBSERVED);
    assert_eq!(
        result["render_retirement"],
        "pin_refused_after_notification"
    );
    assert_eq!(result["output_controls"]["other"], "unchanged");
    assert_eq!(result["output_controls"]["selected"], "notified");
    assert_eq!(result["silent_audio"], "unconfirmed_output_property_change");
    for (field, bad) in [
        ("notified", json!(1)),
        ("refusals", json!(1)),
        ("audio_off", json!(false)),
        ("isolation_verified", json!(true)),
        ("version", json!(2)),
        (MARKER, json!(MARKER)),
    ] {
        let mut stale = worker.clone();
        stale["render_retirement"][field] = bad;
        assert_eq!(
            check(&parent, &stale, OBSERVED)["render_retirement"],
            "unconfirmed"
        );
    }
    worker["render_retirement"]["notified"] = json!(false);
    assert_eq!(
        check(&parent, &worker, OBSERVED)["render_retirement"],
        "pin_refused_without_notification"
    );
    for (field, bad) in [
        ("outputs", json!(1)),
        ("outputs", json!(3)),
        ("checks", json!(68)),
        ("version", json!(2)),
        ("checks", json!(0)),
        ("isolation_verified", json!(true)),
        ("other", json!(MARKER)),
        ("selected", json!(MARKER)),
        (MARKER, json!(MARKER)),
    ] {
        let mut stale = parent.clone();
        stale["connection"]["output_controls"][field] = bad;
        assert!(check(&stale, &worker, OBSERVED)["output_controls"].is_null());
    }
    parent["connection"]["output_controls"]["other"] = json!("changed");
    assert_eq!(
        check(&parent, &worker, OBSERVED)["output_controls"]["other"],
        "changed"
    );
    let mut retained = worker.clone();
    retained["disconnected_endpoints"] = worker["late_endpoints"].clone();
    assert_eq!(
        assess(&parent, &retained).unwrap()["render_retirement"],
        "unconfirmed"
    );
    worker["disconnected_ticks"] = json!(1);
    let incomplete = check(&parent, &worker, "unconfirmed");
    assert_eq!(incomplete["render_retirement"], "unconfirmed");
    assert!(incomplete["output_controls"].is_null());
}

#[test]
fn independent_interval_preserves_the_whole_run_result_even_on_legacy_reports() {
    for (startup_change, route) in [
        (false, "virtual_output_observed"),
        (true, "unconfirmed_output_property_change"),
    ] {
        let (mut parent, worker) = playback(startup_change);
        let result = check(&parent, &worker, OBSERVED);
        assert_eq!(result["silent_audio"], route);
        assert_eq!(result["speaker_silence_drained"], true);
        assert_eq!(
            result["speaker_property_changes"],
            parent["connection"]["speaker_property_changes"]
        );
        if startup_change {
            assert_eq!(
                result["speaker_property_timing"]["last_phase"],
                "before_first_confirmation"
            );
        }
        parent["connection"]
            .as_object_mut()
            .unwrap()
            .remove("speaker_interval");
        let old = check(&parent, &worker, "unconfirmed");
        assert_eq!(old["silent_audio"], route);
        assert_eq!(
            old["speaker_property_timing"],
            result["speaker_property_timing"]
        );
    }
}

#[test]
fn interval_accepts_the_minimum_durations_and_two_measured_samples() {
    let (mut parent, worker) = playback(false);
    let interval = &mut parent["connection"]["speaker_interval"];
    interval["opened_ms"] = json!(13000);
    interval["published_ms"] = json!(15000);
    interval["first_confirmation_ms"] = json!(25000);
    interval["second_confirmation_ms"] = json!(27000);
    interval["disconnect_ms"] = json!(35000);
    interval["observed_ms"] = json!(90000);
    interval["samples"] = json!(3);
    interval["active_samples"] = json!(2);
    check(&parent, &worker, OBSERVED);
    // Three readings fit, but the confirmations are too close together.
    parent["connection"]["speaker_interval"]["second_confirmation_ms"] = json!(26999);
    check(&parent, &worker, "unconfirmed");
}

#[test]
fn interval_requires_a_complete_bounded_record_and_fresh_activity() {
    let (parent, worker) = playback(false);
    let interval = &parent["connection"]["speaker_interval"];
    for field in interval.as_object().unwrap().keys() {
        let mut changed = parent.clone();
        changed["connection"]["speaker_interval"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        check(&changed, &worker, "unconfirmed");
    }
    for (field, invalid) in [
        ("extra", json!(MARKER)),
        ("version", json!(2)),
        ("independent_watch", json!(false)),
        ("independent_watch", json!("true")),
        ("opened_ms", json!(12999)),
        ("published_ms", json!(15249)),
        ("first_confirmation_ms", json!(25299)),
        ("second_confirmation_ms", json!(35401)),
        ("disconnect_ms", json!(35299)),
        ("cleanup_ms", json!(35399)),
        ("observed_ms", json!(45399)),
        ("observed_ms", json!(90001)),
        ("opened_ms", json!(u64::MAX)),
        ("first_confirmation_ms", json!(MARKER)),
        ("cleanup_ms", json!(-1)),
        ("active_samples", json!(1)),
        ("active_samples", json!(6)),
        ("samples", json!(2)),
        // Eight samples require at least 3.5 seconds between confirmations.
        ("samples", json!(8)),
        ("samples", json!(u64::MAX)),
    ] {
        let mut changed = parent.clone();
        changed["connection"]["speaker_interval"][field] = invalid;
        check(&changed, &worker, "unconfirmed");
    }
    let mut changed = parent.clone();
    let connection = &mut changed["connection"];
    connection["silent_console_samples"] = json!(12);
    connection["speaker_interval"]["second_confirmation_ms"] = json!(32700);
    connection["speaker_interval"]["samples"] = json!(13);
    check(&changed, &worker, "unconfirmed");

    // Two samples during setup already qualified as whole-run activity in
    // a no-stream control. They cannot substitute for measured activity.
    let mut setup = parent;
    setup["connection"]["speaker_counts"] = json!([1, 1, 2]);
    setup["connection"]["speaker_interval"]["active_samples"] = json!(0);
    let report = check(&setup, &worker, "unconfirmed");
    assert_eq!(report["silent_audio"], "virtual_output_observed");
}

#[test]
fn only_the_earlier_pinned_callback_can_precede_a_separate_measurement() {
    let (parent, worker) = playback(true);
    let mut volume = parent.clone();
    volume["connection"]["speaker_property_changes"]["pinned"] = json!(["volume_apo_default"]);
    let result = check(&volume, &worker, OBSERVED);
    assert_eq!(result["silent_audio"], "unconfirmed_output_property_change");
    volume["connection"]["speaker_property_timing"]["last_ms"] = json!(13250);
    check(&volume, &worker, "unconfirmed");
    for (scope, labels) in [
        ("pinned", json!(["format"])),
        ("pinned", json!(["volume_apo_default", "unknown"])),
        ("other", json!(["volume_apo_default"])),
        ("pinned", json!(["unknown", "routing"])),
        ("pinned", json!(["unknown", "unknown"])),
        ("other", json!(["unknown"])),
        ("unknown", json!(["unknown"])),
        ("pinned", json!([MARKER])),
    ] {
        let mut changed = parent.clone();
        changed["connection"]["speaker_property_changes"][scope] = labels;
        let result = check(&changed, &worker, "unconfirmed");
        assert_eq!(result["silent_audio"], "unconfirmed_output_property_change");
    }
    for (field, invalid) in [
        ("last_ms", json!(13250)),
        ("last_ms", json!(25801)),
        ("last_ms", json!(45410)),
        ("first_confirmation_ms", json!(25799)),
        ("second_confirmation_ms", json!(28901)),
        ("disconnect_ms", json!(35401)),
        ("cleanup_ms", json!(45401)),
        ("observed_ms", json!(45499)),
        ("tone_permit_ms", json!(27000)),
        ("extra", json!(MARKER)),
    ] {
        let mut changed = parent.clone();
        changed["connection"]["speaker_property_timing"][field] = invalid;
        let result = check(&changed, &worker, "unconfirmed");
        assert_eq!(result["silent_audio"], "unconfirmed_output_property_change");
        assert_eq!(
            result["speaker_property_changes"]["pinned"],
            json!(["unknown"])
        );
    }
    for field in ["speaker_property_changes", "speaker_property_timing"] {
        let mut changed = parent.clone();
        changed["connection"][field] = Value::Null;
        check(&changed, &worker, "unconfirmed");
        let (mut clean, _) = playback(false);
        clean["connection"][field] = parent["connection"][field].clone();
        check(&clean, &worker, "unconfirmed");
    }
}

#[test]
fn interval_needs_the_automatic_link_and_the_original_worker_through_disconnect() {
    let (parent, worker) = playback(false);
    for (field, invalid) in [
        ("allow_prompt", json!(true)),
        ("password_supplied", json!(true)),
        ("connected", json!(false)),
        ("remained_disconnected_for_eight_seconds", json!(false)),
        ("speaker_counts", json!([2, 1, 5])),
        ("speaker_route", json!("provider_idle")),
        ("tone_requested", json!(true)),
    ] {
        let mut changed = parent.clone();
        changed["connection"][field] = invalid;
        check(&changed, &worker, "unconfirmed");
    }
    for (field, invalid) in [
        ("worker_process_pinned", json!(false)),
        ("process_unchanged", json!(false)),
        ("reattached", json!(false)),
        ("settings_confirmations", json!(1)),
        ("action_confirmations", json!(1)),
        ("output_meters", json!({})),
    ] {
        let mut changed = parent.clone();
        changed["connection"]["consumer_resume"][field] = invalid;
        check(&changed, &worker, "unconfirmed");
    }
    for (field, invalid) in [
        ("consumer_resumed", json!(false)),
        ("disconnected_ticks", json!(8)),
        ("disconnected_ms", json!(2999)),
        ("input", json!({})),
    ] {
        let mut changed = worker.clone();
        changed[field] = invalid;
        check(&parent, &changed, "unconfirmed");
    }
    // A different worker or failed cleanup invalidates the entire report.
    let mut other = worker.clone();
    other["pid"] = json!(43);
    assert!(assess(&parent, &other).is_err());
    let mut incomplete = parent;
    incomplete["connection"]["child_absent_after_cleanup"] = json!(false);
    assert!(assess(&incomplete, &worker).is_err());
}

#[test]
fn controls_tones_and_unverified_child_routes_cannot_confirm_silent_playback() {
    let (mut parent, mut worker) = playback(false);
    for (field, invalid) in [
        ("speaker_silence", json!(false)),
        ("speaker_refusal", json!("drain")),
        ("worker_refusal", json!(MARKER)),
        ("elapsed_ms", json!(20001)),
        ("audio_off_watch", Value::Null),
        (
            "default_endpoints",
            worker["disconnected_endpoints"]["default_endpoints"].clone(),
        ),
        (
            "default_endpoints",
            parent["connection"]["console_endpoints"]["default_endpoints"].clone(),
        ),
    ] {
        let mut changed = worker.clone();
        changed["late_endpoints"][field] = invalid;
        check(&parent, &changed, "unconfirmed");
    }
    let mut incomplete = worker.clone();
    incomplete["late_endpoints"]["playback_watch"]["checks_ms"] =
        json!([12000, 12250, 12500, 12750]);
    check(&parent, &incomplete, "unconfirmed");
    for role in ["console", "communications"] {
        let mut changed = worker.clone();
        changed["late_endpoints"]["default_endpoints"]["render"][role] =
            json!({"status":"missing"});
        check(&parent, &changed, "unconfirmed");
    }

    worker["late_endpoints"]
        .as_object_mut()
        .unwrap()
        .remove("speaker_silence");
    let control = check(&parent, &worker, "unconfirmed");
    assert_eq!(control["child_render_watch_complete"], true);
    assert_eq!(control["speaker_silence_drained"], false);
    parent["connection"]["tone_requested"] = json!(true);
    parent["connection"]["consumer_resume"]["output_meters"] = json!({});
    worker["late_endpoints"]["speaker_tone"] = json!(true);
    worker["late_endpoints"]["tone_start_ms"] = json!(3300);
    let tone = check(&parent, &worker, "unconfirmed");
    assert_eq!(tone["speaker_tone_drained"], true);
}
