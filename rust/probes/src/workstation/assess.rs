//! Offline evaluation of the console and worker's final JSON reports. The
//! findings are diagnostic only. They are never authority to start a stream.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::io::Read;

#[path = "assess/attention.rs"]
mod attention;
#[path = "assess/isolation.rs"]
pub(crate) mod isolation;

const LIMIT: u64 = 512 * 1024;

pub(super) fn read(input: impl Read) -> Result<Value> {
    let mut buffer = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut buffer)?;
    ensure!(buffer.len() <= LIMIT as usize, "diagnostic input too large");
    let mut reports = serde_json::Deserializer::from_slice(&buffer).into_iter::<Value>();
    let parent = reports.next().context("missing console report")??;
    let worker = reports.next().context("missing final worker report")??;
    ensure!(
        reports.next().is_none(),
        "expected only the two final reports"
    );
    assess(&parent, &worker)
}

fn identity(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .filter(|n| *n > 0 && *n < u64::from(u32::MAX))
        .context("missing or invalid session or process identifier")
}

// Never echo user-supplied strings or accept a partial capture as an encode.
// The worker runs this exercise only after the private consumer has resumed.
fn pattern_result(pattern: &Value, reattached: bool) -> &'static str {
    if pattern.is_null() {
        return "missing";
    }
    if !reattached {
        return "unconfirmed_resume";
    }
    let capture = &pattern["capture"];
    if pattern["stage"] != "complete"
        || capture["backend"] != "wgc"
        || capture["window_target"] != true
        || capture["client_area"] != true
        || capture["cursor_captured"] != false
        || capture["owned_window_verified"] != true
        || capture["width"] != 320
        || capture["height"] != 192
        || capture["validated_frames"] != 4
        || capture["marker_transitions"] != 3
        || capture["samples_per_frame"] != 6
        || capture["markers_verified"] != true
    {
        return "capture_unconfirmed";
    }
    let encoding = &pattern["encoding"];
    if encoding["status"] == "encoded"
        && encoding["codec"] == "h264"
        && matches!(encoding["encoder"].as_str(), Some("amf" | "nvenc" | "qsv"))
        && encoding["frames_submitted"] == 4
        && encoding["frames_encoded"] == 4
        && matches!(encoding["keyframes"].as_u64(), Some(1..=4))
        && encoding["bytes"].as_u64().is_some_and(|size| size > 0)
    {
        "captured_and_encoded"
    } else {
        "capture_only"
    }
}

const WATCH_CHECKS: usize = 5;
const WATCH_INTERVAL_MS: u64 = 250;

// EnumDisplayMonitors and EnumDisplayDevices can enumerate in different
// orders. Compare the full multiset so we don't collapse identical modes.
// Matching sizes cannot establish ownership or authorize a display.
fn monitor_sizes_agree(late: &Value, corroborated: bool) -> bool {
    let check = &late["monitor_check"];
    if !corroborated || check["stable_round_trip"] != true || check["isolation_verified"] != false {
        return false;
    }
    let sizes = |items: &Value| -> Option<Vec<(u64, u64)>> {
        let items = items.as_array().filter(|v| (1..=16).contains(&v.len()))?;
        let mut result = Vec::with_capacity(items.len());
        for item in items {
            let dimension =
                |field: &str| item[field].as_u64().filter(|n| (240..=16_384).contains(n));
            result.push((dimension("width")?, dimension("height")?));
        }
        result.sort_unstable();
        Some(result)
    };
    sizes(&late["session_displays"])
        .is_some_and(|expected| sizes(&check["displays"]) == Some(expected))
}

/// Record only successful recheck times relative to worker startup. Never
/// retry a failed observation or substitute a new pin during this interval.
#[cfg(any(windows, test))]
pub(super) fn watch_routes(
    mut playback: impl FnMut() -> Option<u64>,
    mut clipboard: impl FnMut() -> Option<u64>,
    mut pause: impl FnMut(std::time::Duration),
) -> [Value; 2] {
    let mut times = [
        Vec::with_capacity(WATCH_CHECKS),
        Vec::with_capacity(WATCH_CHECKS),
    ];
    for index in 0..WATCH_CHECKS {
        if index != 0 {
            pause(std::time::Duration::from_millis(WATCH_INTERVAL_MS));
        }
        let checks: [&mut dyn FnMut() -> Option<u64>; 2] = [&mut playback, &mut clipboard];
        for (samples, check) in times.iter_mut().zip(checks) {
            if samples.len() == index
                && let Some(ms) = check()
            {
                samples.push(ms);
            }
        }
        if times.iter().all(|t| t.len() <= index) {
            break;
        }
    }
    times.map(|samples| json!({"checks_ms": samples, "isolation_verified": false}))
}

// Reports can be supplied offline. Never copy a driver message or a
// caller-supplied label into the assessment, even when it looks plausible.
fn clipboard_refusal(late: &Value, confirmed: bool) -> Option<&'static str> {
    let value = late.get("clipboard_refusal")?;
    if !confirmed {
        return Some("unconfirmed_worker");
    }
    let known = [
        "worker_identity",
        "runtime",
        "subscription", // Previous probes did not distinguish the two subscriptions.
        "history_subscription",
        "roaming_subscription",
        "invalid_subscription_token",
        "settings_query_unavailable",
        "history_enabled",
        "roaming_enabled",
        "notification",
        "drift",
        "wrong_thread",
        "invalid",
    ];
    Some(
        known
            .into_iter()
            .find(|code| value == *code)
            .unwrap_or("unknown"),
    )
}

fn playback_observed(late: &Value, reconnected: bool) -> bool {
    reconnected && watch_times(late, "playback_watch").is_some()
}

fn watch_times(late: &Value, name: &str) -> Option<[u64; WATCH_CHECKS]> {
    let watch = &late[name];
    let times = watch["checks_ms"].as_array()?;
    let received @ 10_000..=20_000 = late["elapsed_ms"].as_u64()? else {
        return None;
    };
    if watch.as_object()?.len() != 2
        || watch["isolation_verified"] != false
        || times.len() != WATCH_CHECKS
    {
        return None;
    }
    let mut samples = [0; WATCH_CHECKS];
    for (sample, value) in samples.iter_mut().zip(times) {
        *sample = value
            .as_u64()
            .filter(|ms| (10_000..=received).contains(ms))?;
    }
    (samples
        .windows(2)
        .all(|pair| matches!(pair[1].checked_sub(pair[0]), Some(WATCH_INTERVAL_MS..=1000)))
        && received - samples.last()? <= 1000)
        .then_some(samples)
}

fn playback_inventory(devices: &Value) -> bool {
    let audio = &devices["audio"]["late"];
    let render = &audio["render"];
    let capture = &audio["capture"];
    render["active_count"] == 1
        && render["contradictory"] == false
        && capture["active_count"] == 0
        && capture["contradictory"] == false
        && ["console", "communications"]
            .iter()
            .all(|role| render[*role] == "present" && capture[*role] == "absent")
}

// Redirection off requires both original fields to be explicitly null.
// Historical reports predate the optional event watch field.
fn redirection_off(connection: &Value) -> bool {
    connection.get("tone_requested").is_none_or(|v| v == false)
        && connection["consumer_resume"].get("output_meters").is_none()
        && connection["speaker_counts"].is_null()
        && connection["speaker_route"].is_null()
        && connection["speaker_startup_events"].is_null()
        && connection["speaker_property_changes"].is_null()
        && connection["speaker_property_timing"].is_null()
        && ["silent_console_samples", "silent_console_unchanged"]
            .iter()
            .all(|key| connection.get(*key).is_some_and(Value::is_null))
        && connection
            .get("silent_console_watch")
            .is_none_or(Value::is_null)
}

fn audio_off_times(late: &Value) -> Option<[u64; WATCH_CHECKS]> {
    if late.get("playback_watch").is_some() || !super::compare::audio_off(late) {
        return None;
    }
    watch_times(late, "audio_off_watch")
}

fn privacy_times(late: &Value) -> Option<[u64; WATCH_CHECKS]> {
    if late.get("clipboard_refusal").is_some() || late.get("input_settings_watch").is_some() {
        return None;
    }
    watch_times(late, "clipboard_watch")
}

/// Check the diagnostic sample locally before starting an exercise. The
/// offline assessor separately requires the independent console report.
pub(super) fn action_sample_ready(late: &Value) -> bool {
    exercise_sample_ready(late, false)
}

pub(super) fn exercise_sample_ready(late: &Value, preserve_settings: bool) -> bool {
    if !super::input_sample_ready(late) || late.get("worker_refusal").is_some() {
        return false;
    }
    let settings = if preserve_settings {
        if late.get("clipboard_refusal").is_some() || late.get("clipboard_watch").is_some() {
            return false;
        }
        watch_times(late, "input_settings_watch")
    } else {
        privacy_times(late)
    };
    let (Some(audio), Some(privacy)) = (audio_off_times(late), settings) else {
        return false;
    };
    // watch_routes samples audio first and waits a full interval after
    // privacy. Independent series can each look valid but disagree on order.
    audio.iter().zip(privacy).all(|(&a, p)| a <= p)
        && audio
            .iter()
            .skip(1)
            .zip(privacy)
            .all(|(&next, p)| next >= p + WATCH_INTERVAL_MS)
}

fn speaker_report_matches(connection: &Value) -> bool {
    let Some([notices, instances, active]) =
        connection["speaker_counts"].as_array().map(Vec::as_slice)
    else {
        return false;
    };
    let (Some(notices), Some(instances), Some(active)) =
        (notices.as_u64(), instances.as_u64(), active.as_u64())
    else {
        return false;
    };
    if notices.max(instances) > super::MAX_SPEAKER_SESSIONS.into()
        || active
            > connection["silent_console_samples"]
                .as_u64()
                .unwrap_or_default()
        || (instances == 0 && active > 0)
    {
        return false;
    }
    connection["speaker_route"] == super::speaker_route(notices, instances, active)
}

// The virtual output reached 0.000080 while the child rendered digital
// silence. Bound that floor at -80 dBFS only on the already selected output.
// The pre-connect baseline and every other output still require exact zero.
pub(super) const VIRTUAL_FLOOR_LIMIT: f32 = 0.0001;
pub(super) const TONE_MINIMUM: f64 = 0.001;

// Require a single uninterrupted burst with a sustained core at least
// 20 dB above the allowed floor. Weaker readings can only be at the edges.
fn continuous_pulse(
    pulse: &Value,
    first: u64,
    last: u64,
    target_samples: u64,
    max_gap_us: u64,
) -> Option<()> {
    let strong = pulse["strong_samples"].as_u64()?;
    let from = pulse["strong_first_ms"].as_u64()?;
    let through = pulse["strong_last_ms"].as_u64()?;
    if pulse.as_object()?.len() != 5
        || pulse["target_runs"].as_u64()? != 1
        || pulse["strong_runs"].as_u64()? != 1
        || !(6..=target_samples).contains(&strong)
        || !(first..=last).contains(&from)
        || !(from..=last).contains(&through)
        || through - from < 150
    {
        return None;
    }

    // The meter sleeps 3 ms between polls. Allow for the two timestamps
    // being truncated to milliseconds when checking the maximum gap.
    let min_gaps = |ms: u64| (ms * 1000).saturating_sub(999).div_ceil(max_gap_us);
    let plausible = |ms: u64, gaps| (min_gaps(ms)..=ms / 3).contains(&gaps);
    let lead = from - first;
    let tail = last - through;
    (plausible(last - first, target_samples - 1)
        && plausible(through - from, strong - 1)
        && (min_gaps(lead) + min_gaps(tail)..=lead / 3 + tail / 3)
            .contains(&(target_samples - strong)))
    .then_some(())
}

// A short pulse at the expected time is supporting evidence only. A peak
// meter has no frequency information and cannot prove acoustic isolation.
fn tone_result(levels: &Value, outputs: &Value, start: &Value) -> Option<&'static str> {
    let count = outputs.as_u64()?;
    let elapsed = levels["elapsed_ms"].as_u64()?;
    let samples = levels["samples"].as_u64()?;
    let max_gap_us = levels["max_gap_us"].as_u64()?;
    let other = levels["other_peak"].as_f64()?;
    let selected = levels["target_peak"].as_f64()?;
    if !(2..=256).contains(&count)
        || levels["outputs"].as_u64()? != count
        || !(500..=30_000).contains(&levels["baseline_ms"].as_u64()?)
        || levels["baseline_samples"].as_u64()? < 20
        || !(1..=50_000).contains(&max_gap_us)
        || !(1_600..=30_000).contains(&elapsed)
        || samples < elapsed / 50
        || !(0.0..=1.0).contains(&other)
        || !(0.0..=1.0).contains(&selected)
    {
        return None;
    }
    if other > 0.0 {
        return Some("other_output_active");
    }
    if selected == 0.0 {
        return None;
    }
    let start = start.as_u64()?;
    let first = levels["first_ms"].as_u64()?;
    let last = levels["last_ms"].as_u64()?;
    let target_samples = levels["target_samples"].as_u64()?;
    if !(450..=elapsed).contains(&start)
        || first > last
        || last > elapsed
        || !(1..=samples).contains(&target_samples)
    {
        return None;
    }
    // The console starts its timer before sending the confirmation. The
    // worker starts its timer only after receiving it. Even allowing for
    // transit, an earlier console peak cannot come from this tone.
    if first < start {
        return Some("virtual_output_active_before_tone");
    }
    // A previous probe had no silent control. Its early peaks remain
    // informative, but it cannot show that the live route settled.
    let grant = levels["granted_ms"].as_u64()?;
    let quiet = levels["quiet_ms"].as_u64()?;
    let quiet_samples = levels["quiet_samples"].as_u64()?;
    let floor = f64::from(VIRTUAL_FLOOR_LIMIT);
    // Keep the measured floor separate. A qualifying peak must rise at
    // least 20 dB over the maximum permitted floor and remain compatible
    // with the low-level 0.006 test signal. Do not mask other outputs.
    if !(0.0..=floor).contains(&levels["quiet_peak"].as_f64()?)
        || !(0.0..=floor).contains(&levels["background_peak"].as_f64()?)
        || !(TONE_MINIMUM..=0.012).contains(&selected)
    {
        return None;
    }
    let startup = &levels["startup"];
    let earlier = startup["target_samples"].as_u64()?;
    let early_peak = startup["target_peak"].as_f64()?;
    if !(3_000..=first).contains(&grant)
        || grant.abs_diff(start) > 450
        || !(1_250..=grant).contains(&quiet)
        || !(30..=samples).contains(&quiet_samples)
        || earlier
            .checked_add(quiet_samples)?
            .checked_add(target_samples)?
            > samples
        || !(0.0..=1.0).contains(&early_peak)
    {
        return None;
    }
    if earlier == 0 {
        if early_peak != 0.0
            || !startup.get("first_ms")?.is_null()
            || !startup.get("last_ms")?.is_null()
        {
            return None;
        }
    } else {
        let last_warmup = startup["last_ms"].as_u64()?;
        if early_peak <= floor
            || startup["first_ms"].as_u64()? > last_warmup
            || last_warmup > grant - quiet
        {
            return None;
        }
    }
    if first > start + 1_000
        || last > elapsed.saturating_sub(300)
        || !(150..=650).contains(&(last - first))
    {
        return None;
    }
    continuous_pulse(&levels["pulse"], first, last, target_samples, max_gap_us)?;
    Some("peak_on_virtual_output_only")
}

// Rebuild the fixed vocabulary. Never echo user-provided device IDs, keys
// or values. Older reports only have the property-change refusal.
fn speaker_property_changes(connection: &Value) -> Option<Value> {
    if connection["silent_console_watch"] != super::SPEAKER_PROPERTIES {
        return None;
    }
    let changes = connection["speaker_property_changes"].as_object()?;
    let scopes = ["pinned", "other", "unknown"];
    if changes.len() != scopes.len() {
        return None;
    }
    let mut result = json!({});
    let mut any = false;
    for scope in scopes {
        let reported = changes.get(scope)?.as_array()?;
        let categories = [
            "format",
            "routing",
            "name",
            "volume_apo_default",
            "other",
            "unknown",
        ];
        if reported.len() > categories.len() {
            return None;
        }
        let labels: Vec<_> = categories
            .into_iter()
            .filter(|kind| reported.iter().any(|value| value == kind))
            .collect();
        if labels.len() != reported.len() {
            return None;
        }
        any |= !labels.is_empty();
        result[scope] = json!(labels);
    }
    any.then_some(result)
}

// The clock starts after sign-in. Allow for the 26 s exercise, up to 45 s
// for desktop teardown and the final checks. Timing alone is insufficient.
pub(super) const MAX_SPEAKER_TIMING_MS: u64 = 90_000;

// Keep the raw aggregate warning even if the optional callback times are
// missing or inconsistent. Equal millisecond timestamps cannot order events.
fn speaker_property_timing(connection: &Value) -> Option<Value> {
    let timing = connection["speaker_property_timing"].as_object()?;
    if timing.len() != 8 {
        return None;
    }
    let ms = |key: &str| timing.get(key)?.as_u64();
    let first = ms("first_ms")?;
    let last = ms("last_ms")?;
    let start = ms("first_confirmation_ms")?;
    let end = ms("second_confirmation_ms")?;
    let disconnect = ms("disconnect_ms")?;
    let cleanup = ms("cleanup_ms")?;
    let observed = ms("observed_ms")?;
    let tone = connection["tone_requested"].as_bool()?;
    let permit = timing.get("tone_permit_ms")?;
    let meters = connection["consumer_resume"].get("output_meters");
    let grant = match (tone, meters) {
        (true, Some(meters)) => meters.get("granted_ms")?,
        (false, None) => &Value::Null,
        _ => return None,
    };
    let permit = if permit.is_null() && grant.is_null() {
        None
    } else {
        let at = permit.as_u64()?;
        let delay = grant.as_u64()?;
        if !tone
            || !(start..end).contains(&at)
            || !(3_000..=30_000).contains(&delay)
            || (at - start).abs_diff(delay) > 450
        {
            return None;
        }
        Some(at)
    };
    if first > last
        || last > observed
        || observed > MAX_SPEAKER_TIMING_MS
        || start < 10_000
        || start >= end
        || end > disconnect
        || disconnect < if tone { 26_000 } else { 20_000 }
        || disconnect > cleanup
        || cleanup > observed
    {
        return None;
    }
    let phase = |at| {
        if [start, end, disconnect, cleanup].contains(&at) || permit == Some(at) {
            "boundary"
        } else if at < start {
            "before_first_confirmation"
        } else if at < end {
            match permit {
                Some(granted) if at < granted => "before_tone_permit",
                Some(_) => "after_tone_permit",
                None => "between_confirmations",
            }
        } else if at < disconnect {
            "after_second_confirmation"
        } else if at < cleanup {
            "during_cleanup"
        } else {
            "after_cleanup"
        }
    };
    Some(json!({
        "first_ms": first, "last_ms": last,
        "first_phase": phase(first), "last_phase": phase(last),
        "first_confirmation_ms": start, "tone_permit_ms": permit,
        "second_confirmation_ms": end, "disconnect_ms": disconnect,
        "cleanup_ms": cleanup, "observed_ms": observed,
    }))
}

// A complete interval can only be emitted after SilenceWindow::finish
// checks both original listeners and the independent strict subscription.
fn speaker_interval(
    connection: &Value,
    route: &str,
    properties: Option<&Value>,
    timing: Option<&Value>,
    interrupted: bool,
) -> Option<()> {
    let interval = connection["speaker_interval"].as_object()?;
    if interval.len() != 11
        || interval.get("version")?.as_u64()? != 1
        || !interval.get("independent_watch")?.as_bool()?
    {
        return None;
    }
    let number = |name: &str| interval.get(name)?.as_u64();
    let opened = number("opened_ms")?;
    let published = number("published_ms")?;
    let first = number("first_confirmation_ms")?;
    let second = number("second_confirmation_ms")?;
    let disconnect = number("disconnect_ms")?;
    let cleanup = number("cleanup_ms")?;
    let observed = number("observed_ms")?;
    let samples = number("samples")?;
    let active = number("active_samples")?;
    let span = second.checked_sub(first)?;
    // The interruption run samples at 100 ms while awaiting a second
    // confirmation *inside* playback. The drain test waits its full 20 s.
    let cadence = if interrupted {
        let response = disconnect.checked_sub(second)?;
        if !(850..=4_000).contains(&span) || !(80..=500).contains(&response) {
            return None;
        }
        100
    } else {
        let duration = if connection["tone_requested"] == true {
            26_000
        } else {
            20_000
        };
        if span < 2_000 || disconnect.checked_sub(published)? < duration {
            return None;
        }
        500
    };
    if opened < 13_000
        || published.checked_sub(opened)? < 2_000
        || first.checked_sub(published)? < 10_000
        || second > disconnect
        || disconnect > cleanup
        || cleanup > observed
        || observed > MAX_SPEAKER_TIMING_MS
        || samples > connection["silent_console_samples"].as_u64()?
        || samples > 1 + span / cadence
        || !(2..=samples).contains(&active)
        || active > connection["speaker_counts"][2].as_u64()?
    {
        return None;
    }
    match route {
        "virtual_output_observed" => (connection.get("speaker_property_changes")?.is_null()
            && connection.get("speaker_property_timing")?.is_null())
        .then_some(()),
        "unconfirmed_output_property_change" => {
            let timing = timing?;
            // Older probes reported the startup volume property as unknown.
            // That can describe a separate interval but cannot qualify the
            // startup property. Require the exact category for that below.
            let changes = properties?;
            (changes["other"].as_array()?.is_empty()
                && changes["unknown"].as_array()?.is_empty()
                && matches!(changes["pinned"].as_array()?.as_slice(), [label]
                    if label == "volume_apo_default" || label == "unknown")
                && timing["last_ms"].as_u64()? < opened
                && timing["observed_ms"].as_u64()? >= observed
                && [
                    "first_confirmation_ms",
                    "second_confirmation_ms",
                    "disconnect_ms",
                    "cleanup_ms",
                ]
                .iter()
                .all(|&key| timing[key] == interval[key]))
            .then_some(())
        }
        _ => None,
    }
}

// Never infer level stability from meter peaks. An older probe without a
// second subscription or per-channel readings keeps its original warning.
fn startup_route(
    route: &'static str,
    properties: Option<&Value>,
    controls: Option<&Value>,
    strict_playback: bool,
) -> &'static str {
    if route == "unconfirmed_output_property_change"
        && strict_playback
        && properties
            .is_some_and(|p| *p == json!({"pinned":["volume_apo_default"],"other":[],"unknown":[]}))
        && controls.is_some_and(|c| {
            c["per_channel"] == true && c["selected"] == "unchanged" && c["other"] == "unchanged"
        })
    {
        "verified_with_benign_startup_volume_apo"
    } else {
        route
    }
}

// Readback of "none" is only evidence that the RDP control accepted a
// setting. Neither endpoint separation nor PID sampling proves no leaks.
fn playback_result(connection: &Value, devices: &Value, observed: bool) -> &'static str {
    let samples = &connection["silent_console_samples"];
    if samples.is_null() {
        return if redirection_off(connection) {
            "not_requested"
        } else {
            "unknown"
        };
    }
    if !samples.as_u64().is_some_and(|count| count >= 12) {
        return "insufficient_samples";
    }
    let properties = connection["silent_console_watch"] == super::SPEAKER_PROPERTIES;
    if !properties
        && (!connection["speaker_property_changes"].is_null()
            || !connection["speaker_property_timing"].is_null())
    {
        return "unknown";
    }
    let routed = properties || connection["silent_console_watch"] == super::SPEAKER_WATCH;
    let sink = connection["silent_console_watch"] == super::CHILD_SINK_WATCH;
    if routed || sink {
        if !matches!(connection["speaker_startup_events"].as_u64(), Some(0..=254))
            || !connection
                .get("silent_console_unchanged")
                .is_some_and(Value::is_null)
            || (sink
                && (connection["speaker_route"] != "console_playback_disabled"
                    || !connection["speaker_counts"].is_null()))
            || (routed && !speaker_report_matches(connection))
        {
            return "unknown";
        }
    } else if connection["silent_console_unchanged"] != true
        || !connection["speaker_route"].is_null()
        || !connection["speaker_counts"].is_null()
        || !connection["speaker_startup_events"].is_null()
    {
        return "unknown";
    }
    let audio = &devices["audio"];
    let comparisons = &audio["comparisons"]["render"];
    let comparison = &comparisons["late_vs_parent"];
    let early = &comparisons["early_vs_parent"]["active"];
    let after = &comparisons["disconnected_vs_parent"];
    if comparison["active"] == "shared" || early == "shared" || after["active"] == "shared" {
        return "shared_render";
    }
    for phase in ["early", "late", "disconnected"] {
        let capture = &audio[phase]["capture"];
        if capture["active"] == "present" {
            return "unexpected_capture";
        }
        if capture["active"] != "no_devices"
            || capture["console"] != "absent"
            || capture["communications"] != "absent"
            || capture["contradictory"] != false
        {
            return "unknown";
        }
    }
    // A vanished output and a replacement output can both be reported as
    // "lost". Require either complete disappearance or the exact same sink.
    let disconnected = &audio["disconnected"]["render"];
    let gone = disconnected["active"] == "no_devices"
        && disconnected["active_count"] == 0
        && disconnected["console"] == "absent"
        && disconnected["communications"] == "absent";
    let retained = disconnected["active"] == "present"
        && disconnected["active_count"] == 1
        && ["active", "console", "communications"].iter().all(|&key| {
            after[key] == "disjoint" && comparisons["disconnected_vs_late"][key] == "retained"
        });
    if disconnected["contradictory"] != false || !(gone || retained) {
        return "unknown";
    }
    let render = &audio["late"]["render"];
    if render["contradictory"] != false {
        return "unknown";
    }
    if render["active"] == "no_devices" {
        return "no_render_endpoint";
    }
    let stable = early == "no_devices"
        || (early == "disjoint" && comparisons["early_vs_late"]["active"] == "stable");
    if stable
        && render["active"] == "present"
        && render["active_count"] == 1
        && comparison["active"] == "disjoint"
        && comparison["console"] == "disjoint"
        && comparison["communications"] == "disjoint"
    {
        return if observed && connection["silent_console_watch"] == super::SESSION_WATCH {
            "distinct_render_candidate"
        } else if observed && connection["silent_console_watch"] == super::MUTED_INVENTORY {
            "muted_endpoint_only"
        } else if observed && sink {
            "child_sink_observed"
        } else if observed && routed {
            match connection["speaker_route"].as_str() {
                Some("provider_active") if properties => "unconfirmed_output_property_change",
                Some("provider_active") => "virtual_output_observed",
                Some("provider_idle") => "virtual_output_idle",
                Some("no_provider_session") => "virtual_output_unopened",
                _ => "unconfirmed_render_candidate",
            }
        } else {
            "unconfirmed_render_candidate"
        };
    }
    "unknown"
}

fn input_result(input: &Value, reconnected: bool, desktop_ready: bool) -> &'static str {
    if input.is_null() {
        return "missing";
    }
    if !reconnected || !desktop_ready {
        return "not_ready";
    }
    let delivery = &input["delivery"];
    if input["scope"] == "targeted_window_messages_only"
        && input["stage"] == "complete"
        && input["isolation_verified"] == false
        && input["input_isolation_verified"] == false
        && input["system_wide_injection"] == false
        && [
            "limited_non_console_rdp_worker",
            "interactive_default_desktop",
            "thread_on_input_desktop",
            "owned_window_verified",
            "no_activation_or_focus_change",
            "rechecked_per_action",
            "ordinary_user_messages_excluded",
        ]
        .iter()
        .all(|field| input["guards"][*field] == true)
        && delivery["mechanism"] == "post_message_owned_window"
        && delivery["sequence_verified"] == true
        && delivery["expected_events"] == 5
        && delivery["delivered_events"] == 5
        && delivery["keyboard_events"] == 2
        && delivery["pointer_events"] == 3
    {
        "targeted_window_messages_only"
    } else {
        "unconfirmed"
    }
}

// The original watch covered only master volume and mute. Preserve those
// reports without claiming they checked individual channel levels.
fn output_controls(connection: &Value, devices: &Value) -> Option<Value> {
    let controls = &connection["output_controls"];
    let outputs = controls["outputs"].as_u64()?;
    let checks = controls["checks"].as_u64()?;
    let per_channel = match (controls["version"].as_u64()?, controls.as_object()?.len()) {
        (1, 6) => false,
        (2, 7) if controls["per_channel"] == true => true,
        _ => return None,
    };
    if controls["isolation_verified"] != false
        || !(2..=256).contains(&outputs)
        || devices["audio"]["parent"]["render"]["active_count"] != outputs
        || devices["audio"]["parent"]["render"]["contradictory"] != false
        || !(13..=u64::from(u32::MAX)).contains(&checks)
        || connection["silent_console_samples"] != checks - 1
    {
        return None;
    }
    let status = |key: &str| match controls[key].as_str()? {
        value @ ("unchanged" | "changed" | "notified" | "unknown") => Some(value),
        _ => None,
    };
    Some(json!({
        "outputs": outputs, "checks":checks, "per_channel":per_channel, "selected":status("selected")?,
        "other":status("other")?, "isolation_verified":false
    }))
}

fn render_retirement(worker: &Value) -> &'static str {
    let retired = &worker["render_retirement"];
    if retired.as_object().is_some_and(|o| o.len() == 5)
        && retired["version"] == 1
        && retired["isolation_verified"] == false
        && retired["refusals"] == 2
        && retired["audio_off"] == true
        && super::compare::audio_off(&worker["disconnected_endpoints"])
    {
        return match retired["notified"].as_bool() {
            Some(true) => "pin_refused_after_notification",
            Some(false) => "pin_refused_without_notification",
            None => "unconfirmed",
        };
    }
    "unconfirmed"
}

// All four markers and the acknowledged second confirmation use the same
// worker clock. No wall-clock conversion or host/worker clock comparison.
fn stopped_while_rendering(worker: &Value, late: &Value) -> Option<Value> {
    let loss = &worker["interrupted_playback"];
    let started = loss["started_ms"].as_u64()?;
    let offered = loss["offered_ms"].as_u64()?;
    let ack = late["elapsed_ms"].as_u64()?;
    let last = loss["last_write_ms"].as_u64()?;
    let stop = loss["stopped_ms"].as_u64()?;
    if loss.as_object()?.len() != 9
        || loss["version"] != 1
        || loss["notified"] != true
        || loss["audio_off"] != true
        || loss["isolation_verified"] != false
        || loss["refusals"] != 2
        || !worker.get("render_retirement")?.is_null()
        || !super::compare::audio_off(&worker["disconnected_endpoints"])
        || [
            "speaker_silence",
            "speaker_refusal",
            "playback_watch",
            "audio_off_watch",
        ]
        .iter()
        .any(|key| late.get(key).is_some())
        || started < 10_000
        || offered.checked_sub(started)? < 850
        || ack.checked_sub(offered)? > 500
        || last <= ack
        || stop.checked_sub(last)? > 250
        || stop.checked_sub(started)? >= 2_000
    {
        return None;
    }
    Some(json!({
        "status":"stopped_during_silent_playback",
        "last_write_to_stop_ms":stop - last,
        "confirmation_to_stop_ms":stop - ack,
        "isolation_verified":false
    }))
}

fn assess(parent: &Value, worker: &Value) -> Result<Value> {
    let connection = &parent["connection"];
    let link = &connection["consumer_resume"];
    let console = identity(&worker["console_id"])?;
    let child = identity(&worker["session_id"])?;
    ensure!(
        console != child
            && connection["scope"] == "lifecycle_evidence_only"
            && worker["scope"] == "progress_evidence_only"
            && parent["isolation_verified"] == false
            && worker["isolation_verified"] == false
            && connection["child_session_id"] == child
            && parent["inventory"]["console_session_id"] == console
            && parent["after"]["console_session_id"] == console
            && connection["provider_hidden_during_observation"] == true
            && connection["console_unchanged"] == true
            && connection["account_matched"] == true
            && connection["child_absent_after_cleanup"] == true
            && connection["rdp_disconnected"] == true,
        "incomplete or conflicting session evidence"
    );
    ensure!(
        link["run_id"].as_str().is_some_and(super::valid_link_id)
            && link["run_id"] == worker["run_id"]
            && link["worker_pid"] == identity(&worker["pid"])?,
        "reports are from different workers or test runs"
    );
    let pinned = link["worker_process_pinned"] == true;
    let consumer_progress = pinned
        && link["process_unchanged"] == true
        && link["reattached"] == true
        && worker["consumer_resumed"] == true
        && link["active_ticks"].as_u64().is_some_and(|n| n >= 8)
        && link["detached_ms"].as_u64().is_some_and(|ms| ms >= 3000);
    let retained = connection["remained_disconnected_for_eight_seconds"] == true;
    let progress = retained
        && worker["disconnected_ticks"]
            .as_u64()
            .is_some_and(|n| n >= 9)
        && worker["disconnected_ms"]
            .as_u64()
            .is_some_and(|ms| ms >= 3000);
    let late = &worker["late_endpoints"];
    let late = if late["elapsed_ms"].as_u64().is_some_and(|ms| ms >= 10_000) {
        late
    } else {
        &Value::Null
    };
    let devices = super::compare::compare(
        &connection["console_endpoints"],
        &worker["early_endpoints"],
        late,
        &worker["disconnected_endpoints"],
    );
    let desktop_ready = super::input_sample_ready(late);
    let corroborated = consumer_progress
        && desktop_ready
        && link["settings_confirmations"].as_u64() == Some(super::SETTINGS_CONFIRMATIONS)
        && late.get("worker_refusal").is_none();
    // All audio modes cap the live link at the two settings confirmations.
    // A worker that also reports an exercise cannot belong to that run.
    let passive = !worker["passive_focus"].is_null() || !link["passive_focus"].is_null();
    let paired = !link["paired_trial"].is_null() || !worker["paired_trial"].is_null();
    let no_exercise = !paired
        && link["action_confirmations"].as_u64() == Some(0)
        && ["input", "pattern"]
            .iter()
            .all(|key| worker.get(*key).is_some_and(Value::is_null))
        && match worker.get("action_watch") {
            Some(watch) => watch.is_null(),
            // Only attributed runs predate the action watch.
            None => connection["silent_console_watch"] == super::SESSION_WATCH,
        };
    let settings_only = no_exercise && !passive;
    let speaker_mode = connection["silent_console_watch"] == super::SPEAKER_WATCH
        || connection["silent_console_watch"] == super::SPEAKER_PROPERTIES
        || connection["silent_console_watch"] == super::CHILD_SINK_WATCH;
    let tone = connection["tone_requested"] == true;
    let levels = &link["output_meters"];
    let interrupt = connection
        .get("interruption_requested")
        .is_some_and(|v| v != false)
        || !worker["interrupted_playback"].is_null();
    let normal = connection.get("tone_requested").is_none_or(|v| v == false)
        && link.get("output_meters").is_none()
        && late.get("speaker_tone").is_none()
        && late.get("tone_start_ms").is_none();
    // A matched no-stream control can complete all five endpoint checks.
    // Keep that observation distinct from a successfully drained stream.
    let render_watch = !interrupt
        && settings_only
        && playback_observed(late, corroborated)
        && late.get("audio_off_watch").is_none()
        && playback_inventory(&devices);
    let observed = render_watch
        && if tone {
            speaker_mode
                && connection["silent_console_watch"] != super::CHILD_SINK_WATCH
                && connection["allow_prompt"] == false
                && late["speaker_tone"] == true
                && late["tone_start_ms"].is_u64()
                && late.get("speaker_silence").is_none()
                && late.get("speaker_refusal").is_none()
                && levels.is_object()
        } else if !normal {
            false
        } else if speaker_mode {
            late["speaker_silence"] == true && late.get("speaker_refusal").is_none()
        } else {
            late.get("speaker_silence").is_none()
        };
    let active_loss = if connection["interruption_requested"] == true
        && connection["tone_requested"] == false
        && settings_only
        && corroborated
        && progress
        && normal
        && playback_inventory(&devices)
    {
        stopped_while_rendering(worker, late)
    } else {
        None
    };
    let route = playback_result(connection, &devices, observed || active_loss.is_some());
    let meter_result = if tone
        && observed
        && matches!(
            route,
            "virtual_output_observed" | "unconfirmed_output_property_change"
        ) {
        tone_result(
            levels,
            &devices["audio"]["parent"]["render"]["active_count"],
            &late["tone_start_ms"],
        )
    } else {
        None
    };
    // Never echo arbitrary diagnostic text from the worker.
    let speaker_refusal = if speaker_mode
        && settings_only
        && corroborated
        && late[if tone {
            "speaker_tone"
        } else {
            "speaker_silence"
        }] == false
    {
        match late["speaker_refusal"].as_str() {
            Some(
                stage @ ("identity"
                | "enumerator"
                | "device"
                | "activate"
                | "mix_format"
                | "device_invalidated"
                | "service_unavailable"
                | "unsupported_format"
                | "endpoint_creation"
                | "device_in_use"
                | "initialize_lookup"
                | "initialize_failed"
                | "session_control"
                | "render_service"
                | "tone_not_quiet"
                | "tone_console"
                | "tone_meter"
                | "tone_format"
                | "tone_incomplete"
                | "buffer_size"
                | "initial_buffer"
                | "initial_release"
                | "initial_padding"
                | "start"
                | "padding"
                | "refill"
                | "release"
                | "drain"
                | "state"
                | "ownership"
                | "stop"
                | "playback_check"),
            ) => Some(stage),
            _ => Some("unconfirmed"),
        }
    } else {
        None
    };
    let no_audio = redirection_off(connection) && corroborated && audio_off_times(late).is_some();
    let refusal = clipboard_refusal(late, corroborated);
    let clipboard = if corroborated && privacy_times(late).is_some() {
        "observed_disabled"
    } else {
        "unconfirmed"
    };
    // Historical reports show what the probe did, but cannot establish
    // continuous observation. Current probes always include the field,
    // including null when they could not start the exercise.
    let watch = worker.get("action_watch");
    let confirmed = |expected: u64, other: &str| {
        corroborated
            && !passive
            && !paired
            && late.get("clipboard_refusal").is_none()
            && redirection_off(connection)
            && link["action_confirmations"].as_u64() == Some(expected)
            && worker.get(other).is_some_and(Value::is_null)
            && watch.is_none_or(|value| {
                action_sample_ready(late)
                    && *value
                        == json!({
                            "version":1,"mode":"audio_off","checks":expected,
                            "refusal":null,"isolation_verified":false
                        })
            })
    };
    let input = input_result(
        &worker["input"],
        confirmed(super::INPUT_CONFIRMATIONS, "pattern"),
        desktop_ready,
    );
    let pattern = pattern_result(
        &worker["pattern"],
        confirmed(super::PATTERN_CONFIRMATIONS, "input"),
    );
    let action_watch = match (watch, input, pattern) {
        (Some(_), "targeted_window_messages_only", "missing") => "observed_during_input",
        (Some(_), "missing", "captured_and_encoded") => "observed_during_capture",
        _ => "unconfirmed",
    };
    // Permission to prompt does not tell us whether Windows showed a dialog.
    // Older reports may lack the explicit no-password or connection evidence.
    let sign_in = match (
        connection["connected"].as_bool(),
        connection["password_supplied"].as_bool(),
        connection["allow_prompt"].as_bool(),
    ) {
        (Some(true), Some(false), Some(false)) => "automatic",
        (Some(true), Some(false), Some(true)) => "prompt_allowed",
        _ => "unconfirmed",
    };
    let passive_focus = if passive
        && no_exercise
        && no_audio
        && normal
        && sign_in == "automatic"
        && connection["tone_requested"] == false
    {
        attention::evaluate(link, worker)
    } else {
        None
    };
    // A settings stability watch may only corroborate the two input
    // windows. It says nothing about whether clipboard sync was disabled.
    let preserve_settings = late.get("input_settings_watch").is_some();
    let paired_watch = if preserve_settings {
        "audio_off_settings_unchanged"
    } else {
        "audio_off"
    };
    let paired_result = if paired
        && !passive
        && no_audio
        && normal
        && progress
        && sign_in == "automatic"
        && connection["tone_requested"] == false
        && connection["interruption_requested"] == false
        && exercise_sample_ready(late, preserve_settings)
        && link["action_confirmations"].as_u64() == Some(2)
        && [
            "input",
            "pattern",
            "passive_focus",
            "interrupted_playback",
            "render_retirement",
        ]
        .iter()
        .all(|key| worker.get(*key).is_some_and(Value::is_null))
        && worker["action_watch"]
            == json!({"version":1,"mode":paired_watch,"checks":2,
             "refusal":null,"isolation_verified":false})
    {
        isolation::evaluate(link, worker)
            .filter(|&mode| !preserve_settings || mode == isolation::Mode::Input)
    } else {
        None
    };
    let properties = speaker_property_changes(connection);
    let timing = if properties.is_some() && settings_only && corroborated {
        speaker_property_timing(connection)
    } else {
        None
    };
    let silent_trial = sign_in == "automatic"
        && normal
        && observed
        && connection["tone_requested"] == false
        && progress
        && matches!(
            route,
            "virtual_output_observed" | "unconfirmed_output_property_change"
        );
    let tone_trial = tone
        && sign_in == "automatic"
        && progress
        && meter_result == Some("peak_on_virtual_output_only");
    let strict_playback = (silent_trial || tone_trial)
        && speaker_interval(
            connection,
            route,
            properties.as_ref(),
            timing.as_ref(),
            false,
        )
        .is_some();
    let interval = if strict_playback && silent_trial {
        "observed_during_silent_playback"
    } else {
        "unconfirmed"
    };
    let controls = (silent_trial || tone_trial || active_loss.is_some())
        .then(|| output_controls(connection, &devices))
        .flatten();
    let interruption = active_loss.filter(|_| {
        sign_in == "automatic"
            && controls.as_ref().is_some_and(|c| {
                c["selected"] == "unchanged"
                    && c["other"] == "unchanged"
                    && (c["per_channel"] == true
                        || properties
                            .as_ref()
                            .is_none_or(|p| p["pinned"][0] != "volume_apo_default"))
            })
            && speaker_interval(
                connection,
                route,
                properties.as_ref(),
                timing.as_ref(),
                true,
            )
            .is_some()
    });
    let route = startup_route(
        route,
        properties.as_ref(),
        controls.as_ref(),
        strict_playback || interruption.is_some(),
    );
    Ok(json!({
        "sign_in":sign_in,
        "passive_focus":passive_focus,
        "interactive_input":isolation::finding(paired, paired_result, isolation::Mode::Input),
        "clipboard_markers":isolation::finding(paired, paired_result, isolation::Mode::Clipboard),
        "action_watch":action_watch,
        "clipboard_sync_settings":clipboard,
        "clipboard_refusal":refusal,
        "worker_process_pinned":pinned,
        "consumer_reconnected_to_same_worker":consumer_progress,
        "speaker_silence_drained": speaker_mode && normal && observed,
        "speaker_tone_drained": tone && observed,
        "tone_route": tone.then_some(route),
        "output_meter": if tone {meter_result.unwrap_or("unconfirmed")} else {"not_requested"},
        "speaker_refusal":speaker_refusal,
        "speaker_property_changes": properties,
        "speaker_property_timing": timing,
        "speaker_interval": interval,
        "output_controls": controls,
        "interrupted_playback": interruption,
        "render_retirement": if silent_trial { render_retirement(worker) } else { "unconfirmed" },
        "speaker_startup_events": if speaker_mode { connection["speaker_startup_events"].as_u64().filter(|n| *n <= 254) } else { None },
        "silent_audio":if normal { route } else if tone { "not_requested" } else { "unknown" },
        "child_render_watch_complete":render_watch,
        "child_playback_observed":observed,
        "child_audio_off_observed":no_audio,
        "settings_worker_confirmed":corroborated,
        "monitor_sizes_agree":monitor_sizes_agree(late, corroborated),
        "input_desktop_sample_ready":desktop_ready,
        "input":input,
        "synthetic_window_after_resume":pattern,
        "windows_session_retained":retained,
        "worker_progress_after_windows_disconnect":progress,
        "devices":devices,
        "isolation_verified":false
    }))
}

#[cfg(test)]
#[path = "assess/action_tests.rs"]
mod action_tests;

#[cfg(test)]
#[path = "assess/interval_tests.rs"]
mod interval_tests;

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn valid_input() -> Value {
        json!({
            "stage":"complete", "scope":"targeted_window_messages_only", "system_wide_injection":false,
            "isolation_verified":false, "input_isolation_verified":false,
            "guards":{"limited_non_console_rdp_worker":true, "interactive_default_desktop":true,
                "thread_on_input_desktop":true,"owned_window_verified":true,"no_activation_or_focus_change":true,
                "rechecked_per_action":true,"ordinary_user_messages_excluded":true},
            "delivery":{"mechanism":"post_message_owned_window","sequence_verified":true,
                "expected_events":5,"delivered_events":5,"keyboard_events":2,"pointer_events":3}
        })
    }

    pub(super) fn valid_pattern() -> Value {
        json!({
            "stage":"complete",
            "capture": {
                "backend":"wgc", "window_target":true, "client_area":true, "cursor_captured":false,
                "owned_window_verified":true, "width":320,"height":192, "validated_frames":4,
                "marker_transitions":3, "samples_per_frame":6, "markers_verified":true
            },
            "encoding":{"status":"encoded", "codec":"h264", "encoder":"amf", "frames_submitted":4,
                "frames_encoded":4,"keyframes":1,"bytes":1010}
        })
    }

    pub(super) fn reports() -> (Value, Value) {
        let run = "11223344-2222-3333-4444-666677778888";
        (
            json!({
            "inventory":{"console_session_id":1},"after":{"console_session_id":1},
            "isolation_verified":false,
            "connection":{
                "silent_console_samples":null,"silent_console_unchanged":null,
                "scope":"lifecycle_evidence_only","child_session_id":2,
                "provider_hidden_during_observation":true,"console_unchanged":true,"account_matched":true,"child_absent_after_cleanup":true,
                "rdp_disconnected":true,"remained_disconnected_for_eight_seconds":true,
                "consumer_resume":{"run_id":run,"worker_pid":42,"reattached":true,
                    "worker_process_pinned":true,"process_unchanged":true,"settings_confirmations":2,"active_ticks":12,"detached_ms":3750}
            }}),
            json!({"isolation_verified":false,"scope":"progress_evidence_only","pid":42,
            "run_id":run,"console_id":1,"session_id":2,"consumer_resumed":true,
            "input":null,"pattern":null,"disconnected_ticks":13,"disconnected_ms":3200}),
        )
    }

    #[test]
    fn automatic_sign_in_requires_an_explicit_success_without_a_prompt_or_password() {
        let (mut parent, worker) = reports();
        assert_eq!(assess(&parent, &worker).unwrap()["sign_in"], "unconfirmed");
        parent["connection"]["connected"] = json!(true);
        parent["connection"]["password_supplied"] = json!(false);
        parent["connection"]["allow_prompt"] = json!(false);
        let report = assess(&parent, &worker).unwrap();
        assert_eq!(report["sign_in"], "automatic");
        assert_eq!(report["isolation_verified"], false);
        for (field, invalid) in [
            ("connected", json!(false)),
            ("password_supplied", json!(true)),
            ("allow_prompt", json!("false")),
        ] {
            let mut changed = parent.clone();
            changed["connection"][field] = invalid;
            assert_eq!(assess(&changed, &worker).unwrap()["sign_in"], "unconfirmed");
            changed["connection"].as_object_mut().unwrap().remove(field);
            assert_eq!(assess(&changed, &worker).unwrap()["sign_in"], "unconfirmed");
        }
        parent["connection"]["allow_prompt"] = json!(true);
        assert_eq!(
            assess(&parent, &worker).unwrap()["sign_in"],
            "prompt_allowed"
        );
    }

    #[test]
    fn clipboard_settings_need_continuous_observation_independent_of_audio() {
        use std::cell::Cell;
        for lost in [None, Some(0), Some(1)] {
            let time = Cell::new(10_000);
            let check = |route| {
                if lost == Some(route) {
                    assert!(time.get() <= 10_500, "must never retry a failed watch");
                    if time.get() == 10_500 {
                        return None;
                    }
                }
                Some(time.get())
            };
            let [audio, clipboard] =
                watch_routes(|| check(0), || check(1), |_| time.set(time.get() + 250));
            let (parent, mut worker) = reports();
            let mut late = ready_desktop();
            late["elapsed_ms"] = json!(11250);
            late["playback_watch"] = audio;
            late["clipboard_watch"] = clipboard;
            assert_eq!(playback_observed(&late, true), lost != Some(0));
            worker["late_endpoints"] = late;
            let result = assess(&parent, &worker).unwrap();
            assert_eq!(result["isolation_verified"], false);
            assert_eq!(
                result["clipboard_sync_settings"],
                if lost == Some(1) {
                    "unconfirmed"
                } else {
                    "observed_disabled"
                }
            );
            worker["consumer_resumed"] = json!(false);
            assert_eq!(
                assess(&parent, &worker).unwrap()["clipboard_sync_settings"],
                "unconfirmed"
            );
            worker["consumer_resumed"] = json!(true);
            worker["late_endpoints"]["clipboard_watch"]["unexpected"] = json!("sensitive");
            let result = assess(&parent, &worker).unwrap();
            assert_eq!(result["clipboard_sync_settings"], "unconfirmed");
            assert!(!result.to_string().contains("sensitive"));
        }
    }

    #[test]
    fn clipboard_refusals_are_local_labels_and_override_apparent_success() {
        let (parent, mut worker) = reports();
        let mut late = ready_desktop();
        late["elapsed_ms"] = json!(11250);
        late["clipboard_watch"] = json!({
            "checks_ms":[10000,10250,10500,10750,11000],"isolation_verified":false
        });
        worker["late_endpoints"] = late;
        for (error, expected) in [
            (json!("notification"), "notification"),
            (json!("subscription"), "subscription"),
            (json!("history_subscription"), "history_subscription"),
            (json!("roaming_subscription"), "roaming_subscription"),
            (
                json!("invalid_subscription_token"),
                "invalid_subscription_token",
            ),
            (json!("history_subscription: sensitive content"), "unknown"),
            (json!("history_enabled"), "history_enabled"),
            (json!("roaming_enabled"), "roaming_enabled"),
            (
                json!("settings_query_unavailable"),
                "settings_query_unavailable",
            ),
            (json!("sensitive content"), "unknown"),
            (json!({"message":"sensitive content"}), "unknown"),
            (Value::Null, "unknown"),
        ] {
            worker["late_endpoints"]["clipboard_refusal"] = error;
            let report = assess(&parent, &worker).unwrap();
            assert_eq!(report["clipboard_refusal"], expected);
            assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
            assert!(!report.to_string().contains("sensitive"));
        }
        worker["late_endpoints"]["clipboard_refusal"] = json!("history_enabled");
        worker["consumer_resumed"] = json!(false);
        let report = assess(&parent, &worker).unwrap();
        assert_eq!(report["clipboard_refusal"], "unconfirmed_worker");
    }

    #[test]
    fn disabled_audio_needs_both_session_confirmations_and_positive_absence() {
        let (parent, mut worker) = reports();
        let watch = json!({"checks_ms":[10000,10250,10500,10750,11000],"isolation_verified":false});
        let empty = json!({"active_digests":[],"console":{"status":"missing"},"communications":{"status":"missing"}});
        let mut late = ready_desktop();
        late["elapsed_ms"] = json!(11250);
        late["audio_off_watch"] = watch.clone();
        late["clipboard_watch"] = watch;
        late["default_endpoints"] = json!({"render":empty,"capture":empty});
        worker["late_endpoints"] = late;
        let result = assess(&parent, &worker).unwrap();
        assert_eq!(result["child_audio_off_observed"], true);
        assert_eq!(result["child_playback_observed"], false);
        assert_eq!(result["clipboard_sync_settings"], "observed_disabled");
        assert_eq!(result["isolation_verified"], false);
        let mut conflict = parent.clone();
        conflict["connection"]["speaker_property_timing"] = json!({});
        let report = assess(&conflict, &worker).unwrap();
        assert_eq!(report["child_audio_off_observed"], false);
        assert_eq!(report["silent_audio"], "unknown");
        assert!(report["speaker_property_timing"].is_null());
        for field in ["silent_console_samples", "silent_console_unchanged"] {
            let mut changed = parent.clone();
            changed["connection"].as_object_mut().unwrap().remove(field);
            let report = assess(&changed, &worker).unwrap();
            assert_eq!(report["child_audio_off_observed"], false);
            assert_eq!(report["silent_audio"], "unknown");
        }
        for n in [Value::Null, json!(0), json!(1), json!(3), json!("2")] {
            let mut changed = parent.clone();
            changed["connection"]["consumer_resume"]["settings_confirmations"] = n;
            let report = assess(&changed, &worker).unwrap();
            assert_eq!(report["child_audio_off_observed"], false);
            assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
        }
        for flow in ["render", "capture"] {
            for field in ["active_digests", "console", "communications"] {
                let mut changed = worker.clone();
                changed["late_endpoints"]["default_endpoints"][flow][field] = Value::Null;
                assert_eq!(
                    assess(&parent, &changed).unwrap()["child_audio_off_observed"],
                    false
                );
            }
        }
        for field in ["worker_refusal", "playback_watch"] {
            let mut changed = worker.clone();
            changed["late_endpoints"][field] = json!("invalid");
            assert_eq!(
                assess(&parent, &changed).unwrap()["child_audio_off_observed"],
                false
            );
        }
        worker["late_endpoints"]["audio_off_watch"]["checks_ms"] = json!([10000]);
        assert_eq!(
            assess(&parent, &worker).unwrap()["child_audio_off_observed"],
            false
        );
    }

    #[test]
    fn preexisting_virtual_output_activity_cannot_confirm_the_tone() {
        // Only aggregate meter data from the first six-output hardware run.
        let mut levels = json!({
            "outputs":6, "baseline_samples":3348, "baseline_ms":10875, "max_gap_us":5616,
            "elapsed_ms":9319, "samples":2757, "target_samples":866,
            "target_peak":0.34743, "other_peak":0.0, "first_ms":261, "last_ms":3791
        });
        let result = |m: &Value| tone_result(m, &json!(6), &json!(2472));
        assert_eq!(result(&levels), Some("virtual_output_active_before_tone"));
        levels["other_peak"] = json!(0.00001);
        assert_eq!(result(&levels), Some("other_output_active"));
    }

    pub(super) fn pulse_report(
        window: std::ops::RangeInclusive<u64>,
        inside: f32,
        outside: f32,
    ) -> Value {
        use super::super::peaks::Levels;
        use std::time::Duration;

        let mut levels = Levels::default();
        let step = Duration::from_millis(5);
        for ms in (5..=5000).step_by(5) {
            let selected = match ms {
                100..=1500 => 0.3,
                3400..=3700 if window.contains(&ms) => inside,
                3400..=3700 => outside,
                _ => 0.000072,
            };
            levels.sample(Duration::from_millis(ms), [0., selected]);
            if ms == 3300 {
                assert!(levels.permit(step).unwrap());
            }
        }
        levels.report(2, 400, Duration::from_secs(2), step)
    }

    #[test]
    fn only_a_continuous_strong_pulse_can_support_the_tone() {
        let result = |m: &Value| tone_result(m, &json!(2), &json!(3300));
        let faded = pulse_report(3410..=3690, 0.005, 0.0002);
        assert_eq!(result(&faded), Some("peak_on_virtual_output_only"));
        assert_eq!(
            faded["pulse"],
            json!({
                "target_runs":1, "strong_runs":1, "strong_samples":57,
                "strong_first_ms":3410, "strong_last_ms":3690
            })
        );

        // All of these have a 300 ms activity span and a plausible maximum.
        for interrupted in [
            pulse_report(3420..=3675, 0., 0.005),
            pulse_report(3550..=3550, VIRTUAL_FLOOR_LIMIT, 0.005),
            pulse_report(3550..=3550, 0.0002, 0.005),
            pulse_report(3550..=3550, 0.005, 0.0002),
            pulse_report(3500..=3645, 0.005, 0.0002),
        ] {
            assert_eq!(result(&interrupted), None, "{}", interrupted["pulse"]);
        }
    }

    #[test]
    fn pulse_counts_must_agree_with_the_meter_timing() {
        let report = pulse_report(3410..=3690, 0.005, 0.0002);
        for (field, invalid) in [
            ("target_runs", json!(2)),
            ("strong_runs", json!(0)),
            ("strong_runs", Value::Null),
            ("strong_samples", json!(6)), // Too few to span 280 ms at this gap.
            ("strong_samples", json!(61)), // No readings left for the fades.
            ("strong_samples", json!(62)),
            ("strong_samples", json!(u64::MAX)),
            ("strong_first_ms", json!(3399)),
            ("strong_first_ms", json!(3600)),
            ("strong_last_ms", json!(3701)),
            ("strong_last_ms", json!(3400)),
            ("strong_last_ms", json!(u64::MAX)),
            ("unknown", json!("private-marker")),
        ] {
            let mut changed = report.clone();
            changed["pulse"][field] = invalid.clone();
            assert_eq!(
                tone_result(&changed, &json!(2), &json!(3300)),
                None,
                "{field}={invalid}"
            );
        }
    }

    // Replay only the aggregate measurements from the six-output pulse.
    // Session metadata and endpoint identities come from the synthetic pair.
    fn check_six_output_pulse(mut parent: Value, mut worker: Value) {
        let connection = &mut parent["connection"];
        let outputs =
            connection["console_endpoints"]["default_endpoints"]["render"]["active_digests"]
                .as_array_mut()
                .unwrap();
        for n in 3..=6 {
            outputs.push(json!(super::super::compare::endpoint_digest(&format!(
                "Console-{n}"
            ))));
        }
        connection["silent_console_watch"] = json!(super::super::SPEAKER_PROPERTIES);
        connection["consumer_resume"]["output_meters"] = json!({
            "outputs":6, "baseline_ms":10937, "baseline_samples":3368, "max_gap_us":6712,
            "elapsed_ms":15219, "samples":4480, "target_samples":116,
            "first_ms":5228, "last_ms":5623, "target_peak":0.006106717977672815, "other_peak":0.0,
            "granted_ms":5080, "quiet_ms":3514, "quiet_samples":1019,
            "quiet_peak":7.969596481416374e-05, "background_peak":7.481875945813954e-05,
            "startup":{
                "first_ms":203,"last_ms":1562,"target_samples":401,"target_peak":0.3474288284778595,
                "peak_by_second":[0.3474288284778595,0.06659090518951416,6.594839942408726e-05,
                    6.464538455475122e-05,7.969596481416374e-05,6.164547812659293e-05]
            }
        });
        worker["late_endpoints"]["tone_start_ms"] = json!(5092);
        let replay = |trial: &Value| {
            let report = read(format!("{trial}\n{worker}").as_bytes()).unwrap();
            assert_eq!(report["speaker_tone_drained"], true);
            // This run predates the continuous pulse measurement.
            assert_eq!(report["output_meter"], "unconfirmed");
            assert_eq!(report["tone_route"], "unconfirmed_output_property_change");
            assert_eq!(report["silent_audio"], "not_requested");
            assert_eq!(report["isolation_verified"], false);
            report
        };
        // The original run predates classification. A pulse cannot identify
        // the changed endpoint or property. All subsequent labels are synthetic.
        assert!(connection.get("speaker_property_changes").is_none());
        assert_eq!(
            replay(&parent).get("speaker_property_changes"),
            Some(&Value::Null)
        );
        assert!(replay(&parent)["speaker_property_timing"].is_null());
        for evidence in [
            json!({"pinned":["format"],"other":[],"unknown":[]}),
            json!({"pinned":[],"other":["name","other"],"unknown":[]}),
            json!({"pinned":[],"other":[],"unknown":["unknown"]}),
        ] {
            parent["connection"]["speaker_property_changes"] = evidence.clone();
            assert_eq!(replay(&parent)["speaker_property_changes"], evidence);
        }
        parent["connection"]["speaker_property_timing"] = json!({
            "first_ms":11100, "last_ms":26109, "first_confirmation_ms":10937,
            "tone_permit_ms":16018, "second_confirmation_ms":19100,
            "disconnect_ms":26104, "cleanup_ms":34400, "observed_ms":34420
        });
        let timed = replay(&parent);
        assert_eq!(
            timed["speaker_property_timing"]["first_phase"],
            "before_tone_permit"
        );
        assert_eq!(
            timed["speaker_property_timing"]["last_phase"],
            "during_cleanup"
        );
        for (field, invalid) in [
            ("first_ms", json!(26110)),
            ("last_ms", json!(34421)),
            ("first_ms", json!(-1)),
            ("last_ms", json!(1.5)),
            ("first_confirmation_ms", json!(9900)),
            ("second_confirmation_ms", json!(26105)),
            ("tone_permit_ms", json!(10936)),
            ("tone_permit_ms", json!(19101)),
            ("tone_permit_ms", json!(13000)),
            ("tone_permit_ms", Value::Null),
            ("disconnect_ms", json!(34401)),
            ("cleanup_ms", json!(34421)),
            ("observed_ms", json!(u64::MAX)),
            ("first_ms", json!("private-marker")),
            ("first_phase", json!("private-marker")),
        ] {
            let mut changed = parent.clone();
            changed["connection"]["speaker_property_timing"][field] = invalid;
            let report = replay(&changed);
            assert!(report["speaker_property_timing"].is_null(), "{field}");
            assert!(!report.to_string().contains("private-marker"));
        }
        parent["connection"]["speaker_property_changes"]["other"] = json!(["private-marker"]);
        let redacted = replay(&parent);
        assert!(redacted["speaker_property_changes"].is_null());
        assert!(redacted["speaker_property_timing"].is_null());
        assert!(!redacted.to_string().contains("private-marker"));
    }

    #[test]
    fn playback_watch_requires_all_live_rechecks_after_reconnect() {
        use std::{cell::Cell, time::Duration};
        let clock = Cell::new(10_000);
        let sample = |fail_at| {
            clock.set(10_000);
            let [watch, _] = watch_routes(
                || (clock.get() != fail_at).then_some(clock.get()),
                || None,
                |delay| {
                    assert_eq!(delay, Duration::from_millis(250));
                    clock.set(clock.get() + 250);
                },
            );
            let mut sample = ready_desktop();
            sample["elapsed_ms"] = json!(11250);
            sample["playback_watch"] = watch;
            sample
        };
        let good = sample(0);
        assert!(playback_observed(&good, true));
        assert!(!playback_observed(&good, false));
        for fail_at in [10000, 10250, 10500, 10750, 11000] {
            assert!(!playback_observed(&sample(fail_at), true));
            assert_eq!(clock.get(), fail_at);
        }
        for bad in [
            json!([9999, 10250, 10500, 10750, 11000]),
            json!([10000, 10250, 10500, 10750, 11000, 11250]),
            json!([10000, 10250, 10500, 10500, 11000]),
            json!([10000, 10250, 10500, 10750, 10999]),
            json!([10000, 10250, 10500, 10750, 11251]),
            json!([10000, 10250, "10500", 10750, 11000]),
            json!([10000, 10250, 10500, 10750, u64::MAX]),
            Value::Null,
        ] {
            let mut changed = good.clone();
            changed["playback_watch"]["checks_ms"] = bad;
            assert!(!playback_observed(&changed, true));
        }
        for bad in [10999, 12001, 20001] {
            let mut changed = good.clone();
            changed["elapsed_ms"] = json!(bad);
            assert!(!playback_observed(&changed, true));
        }
        let (mut parent, mut worker) = reports();
        worker["late_endpoints"] = good;
        assert_eq!(
            assess(&parent, &worker).unwrap()["child_playback_observed"],
            false
        );
        let role = |id: Option<&str>| {
            let Some(id) = id else {
                return json!({"console":{"status":"missing"},"communications":{"status":"missing"},"active_digests":[]});
            };
            let digest = super::super::compare::endpoint_digest(id);
            let default = json!({"status":"ok","digest":digest});
            json!({"console":default,"communications":default,"active_digests":[digest]})
        };
        let inventory = |id: Option<&str>| json!({"default_endpoints":{"render":role(id),"capture":role(None)}});
        let connection = &mut parent["connection"];
        connection["silent_console_samples"] = json!(35);
        connection["silent_console_unchanged"] = json!(true);
        connection["silent_console_watch"] = json!(super::super::SESSION_WATCH);
        connection["consumer_resume"]["action_confirmations"] = json!(0);
        connection["console_endpoints"] = inventory(Some("Console-1"));
        worker["early_endpoints"] = inventory(None);
        worker["disconnected_endpoints"] = inventory(None);
        let valid = inventory(Some("Child-1"));
        worker["late_endpoints"]["default_endpoints"] = valid["default_endpoints"].clone();
        let result = assess(&parent, &worker).unwrap();
        assert_eq!(result["child_playback_observed"], true);
        assert_eq!(result["silent_audio"], "distinct_render_candidate");
        assert!(!result.to_string().contains("sha256:"));
        parent["connection"]["silent_console_watch"] = json!(super::super::MUTED_INVENTORY);
        let unconfirmed = |parent: &Value, worker: &Value| {
            let report = assess(parent, worker).unwrap();
            assert_eq!(report["child_playback_observed"], false);
            assert_eq!(report["silent_audio"], "unconfirmed_render_candidate");
            assert_eq!(report["isolation_verified"], false);
        };
        unconfirmed(&parent, &worker);
        worker["action_watch"] = Value::Null;
        let muted = assess(&parent, &worker).unwrap();
        assert_eq!(muted["silent_audio"], "muted_endpoint_only");
        assert_eq!(muted["isolation_verified"], false);
        assert_eq!(muted["child_audio_off_observed"], false);
        let mut routed = parent.clone();
        let mut speaker_worker = worker.clone();
        routed["connection"]["speaker_startup_events"] = json!(2);
        routed["connection"]["silent_console_watch"] = json!(super::super::SPEAKER_WATCH);
        routed["connection"]["speaker_route"] = json!("provider_active");
        routed["connection"]["speaker_counts"] = json!([2, 2, 3]);
        let control = assess(&routed, &worker).unwrap();
        assert_eq!(control["child_render_watch_complete"], true);
        assert_eq!(control["child_playback_observed"], false);
        assert_eq!(control["speaker_silence_drained"], false);
        assert_eq!(control["isolation_verified"], false);
        for field in ["audio_off_watch", "worker_refusal", "playback_watch"] {
            let mut invalid = worker.clone();
            invalid["late_endpoints"][field] = Value::Null;
            let rejected = assess(&routed, &invalid).unwrap();
            assert_eq!(rejected["child_render_watch_complete"], false);
            assert_eq!(rejected["child_playback_observed"], false);
        }
        assert_eq!(assess(&routed, &worker).unwrap()["silent_audio"], "unknown");
        routed["connection"]["silent_console_unchanged"] = Value::Null;
        assert_eq!(
            assess(&routed, &worker).unwrap()["silent_audio"],
            "unconfirmed_render_candidate"
        );
        speaker_worker["late_endpoints"]["speaker_silence"] = json!(false);
        for (refusal, expected) in [
            ("initialize_lookup", "initialize_lookup"),
            ("private_label", "unconfirmed"),
        ] {
            speaker_worker["late_endpoints"]["speaker_refusal"] = json!(refusal);
            let failure = assess(&routed, &speaker_worker).unwrap();
            assert_eq!(failure["speaker_refusal"], expected);
            assert_eq!(failure["speaker_silence_drained"], false);
            assert_eq!(failure["child_playback_observed"], false);
            assert!(!failure.to_string().contains("private_label"));
        }
        speaker_worker["late_endpoints"]
            .as_object_mut()
            .unwrap()
            .remove("speaker_refusal");
        let mut tone = routed.clone();
        let mut tone_worker = worker.clone();
        let outputs = tone["connection"]["console_endpoints"]["default_endpoints"]["render"]["active_digests"].as_array_mut().unwrap();
        outputs.push(json!(super::super::compare::endpoint_digest("Console-2")));
        tone["connection"]["tone_requested"] = json!(true);
        tone["connection"]["allow_prompt"] = json!(false);
        tone["connection"]["consumer_resume"]["output_meters"] =
            pulse_report(3400..=3700, 0.005, 0.);
        tone_worker["late_endpoints"]["speaker_tone"] = json!(true);
        tone_worker["late_endpoints"]["tone_start_ms"] = json!(3300);
        let report = assess(&tone, &tone_worker).unwrap();
        assert_eq!(report["output_meter"], "peak_on_virtual_output_only");
        assert_eq!(report["tone_route"], "virtual_output_observed");
        assert!(report["speaker_property_changes"].is_null());
        assert_eq!(report["speaker_silence_drained"], false);
        assert_eq!(report["speaker_tone_drained"], true);
        assert_eq!(report["isolation_verified"], false);
        check_six_output_pulse(tone.clone(), tone_worker.clone());
        let mut change = tone.clone();
        let evidence = json!({"pinned":["format"],"other":["name","other"],"unknown":["unknown"]});
        change["connection"]["speaker_property_changes"] = evidence.clone();
        let conflict = assess(&change, &tone_worker).unwrap();
        assert_eq!(conflict["tone_route"], "unknown");
        assert_eq!(conflict["output_meter"], "unconfirmed");
        assert!(conflict["speaker_property_changes"].is_null());
        change["connection"]["silent_console_watch"] = json!(super::super::SPEAKER_PROPERTIES);
        let changed_route = assess(&change, &tone_worker).unwrap();
        assert_eq!(
            changed_route["tone_route"],
            "unconfirmed_output_property_change"
        );
        assert_eq!(changed_route["output_meter"], "peak_on_virtual_output_only");
        assert_eq!(changed_route["isolation_verified"], false);
        for (field, bad) in [
            ("target_peak", json!(0.0)),
            ("target_peak", json!(0.00011)),
            ("target_peak", json!(0.34743)),
            ("quiet_peak", json!(0.00011)),
            ("quiet_peak", Value::Null),
            ("background_peak", json!(0.00011)),
            ("baseline_samples", json!(1)),
            ("other_peak", Value::Null),
            ("max_gap_us", json!(60_000)),
            ("max_gap_us", json!(4_900)),
            ("outputs", json!(1)),
            ("target_samples", json!(1)),
            ("target_samples", json!(60)),
            ("target_samples", json!(62)),
            ("pulse", Value::Null),
            ("first_ms", json!(3800)),
            ("startup", Value::Null),
            ("granted_ms", Value::Null),
            ("granted_ms", json!(3401)),
            ("quiet_ms", json!(1249)),
            ("quiet_ms", json!(1900)),
            ("quiet_samples", json!(0)),
            ("last_ms", json!(2400)),
        ] {
            let mut changed = tone.clone();
            changed["connection"]["consumer_resume"]["output_meters"][field] = bad.clone();
            assert_eq!(
                assess(&changed, &tone_worker).unwrap()["output_meter"],
                "unconfirmed",
                "{field}={bad}"
            );
        }
        tone["connection"]["consumer_resume"]["output_meters"]["other_peak"] = json!(0.00001);
        assert_eq!(
            assess(&tone, &tone_worker).unwrap()["output_meter"],
            "other_output_active"
        );
        tone_worker["late_endpoints"]["speaker_silence"] = json!(true);
        assert_eq!(
            assess(&tone, &tone_worker).unwrap()["speaker_tone_drained"],
            false
        );
        assert_eq!(
            assess(&routed, &tone_worker).unwrap()["speaker_silence_drained"],
            false
        );

        speaker_worker["late_endpoints"]["speaker_silence"] = json!(true);
        let result = assess(&routed, &speaker_worker).unwrap();
        assert_eq!(result["silent_audio"], "virtual_output_observed");
        assert_eq!(result["isolation_verified"], false);
        routed["connection"]["silent_console_watch"] = json!(super::super::SPEAKER_PROPERTIES);
        let result = assess(&routed, &speaker_worker).unwrap();
        assert_eq!(result["silent_audio"], "unconfirmed_output_property_change");
        assert!(result["speaker_property_changes"].is_null());
        assert_eq!(result["isolation_verified"], false);
        let mut silent = routed.clone();
        silent["connection"]["speaker_property_changes"] = evidence.clone();
        silent["connection"]["tone_requested"] = json!(false);
        silent["connection"]["speaker_property_timing"] = json!({
            "first_ms":11100, "last_ms":20010, "first_confirmation_ms":10937,
            "tone_permit_ms":null, "second_confirmation_ms":16000,
            "disconnect_ms":20010, "cleanup_ms":28400, "observed_ms":28420
        });
        let result = read(format!("{silent}\n{speaker_worker}").as_bytes()).unwrap();
        assert_eq!(result["speaker_property_changes"], evidence);
        assert_eq!(
            result["speaker_property_timing"]["first_phase"],
            "between_confirmations"
        );
        assert_eq!(result["speaker_property_timing"]["last_phase"], "boundary");
        assert_eq!(result["silent_audio"], "unconfirmed_output_property_change");
        assert_eq!(result["speaker_silence_drained"], true);
        assert_eq!(result["output_meter"], "not_requested");
        assert_eq!(result["isolation_verified"], false);
        silent["connection"]["speaker_property_changes"] = Value::Null;
        silent["connection"]["silent_console_watch"] = json!(super::super::SPEAKER_WATCH);
        let conflict = assess(&silent, &speaker_worker).unwrap();
        assert_eq!(conflict["silent_audio"], "unknown");
        assert!(conflict["speaker_property_timing"].is_null());
        routed["connection"]["silent_console_watch"] = json!(super::super::SPEAKER_WATCH);
        for counts in [
            json!([2, 1, 3]),
            json!([2, 2, 1]),
            json!([9, 9, 2]),
            json!([2, 2, 100]),
            json!([0, 0, 2]),
            Value::Null,
        ] {
            routed["connection"]["speaker_counts"] = counts;
            assert_eq!(
                assess(&routed, &speaker_worker).unwrap()["silent_audio"],
                "unknown"
            );
        }
        routed["connection"]["speaker_counts"] = json!([0, 0, 0]);
        routed["connection"]["speaker_route"] = json!("no_provider_session");
        assert_eq!(
            assess(&routed, &speaker_worker).unwrap()["silent_audio"],
            "virtual_output_unopened"
        );
        routed["connection"]["silent_console_watch"] = json!(super::super::CHILD_SINK_WATCH);
        assert_eq!(
            assess(&routed, &speaker_worker).unwrap()["silent_audio"],
            "unknown"
        );
        routed["connection"]["speaker_counts"] = Value::Null;
        routed["connection"]["speaker_route"] = json!("console_playback_disabled");
        let sink = assess(&routed, &speaker_worker).unwrap();
        assert_eq!(sink["silent_audio"], "child_sink_observed");
        assert_eq!(sink["isolation_verified"], false);
        routed["connection"]["speaker_route"] = json!("junk");
        assert_eq!(assess(&routed, &worker).unwrap()["silent_audio"], "unknown");
        for label in [super::super::SESSION_WATCH, super::super::MUTED_INVENTORY] {
            let mut console = parent.clone();
            console["connection"]["silent_console_watch"] = json!(label);
            for key in ["input", "pattern", "action_watch"] {
                let mut mixed = worker.clone();
                mixed[key] = json!({"status":"unexpected"});
                unconfirmed(&console, &mixed);
            }
            for count in [Value::Null, json!("0"), json!(1), json!(10), json!(13)] {
                console["connection"]["consumer_resume"]["action_confirmations"] = count;
                unconfirmed(&console, &worker);
            }
        }
        parent["connection"]["console_endpoints"] = inventory(Some("CHILD-1"));
        assert_eq!(
            assess(&parent, &worker).unwrap()["silent_audio"],
            "shared_render"
        );
        parent["connection"]["console_endpoints"] = inventory(Some("Console-1"));
        parent["connection"]["silent_console_watch"] = json!(super::super::SESSION_WATCH);
        worker["consumer_resumed"] = json!(false);
        assert_eq!(
            assess(&parent, &worker).unwrap()["silent_audio"],
            "unconfirmed_render_candidate"
        );
        worker["consumer_resumed"] = json!(true);
        worker["late_endpoints"]["playback_watch"]["private"] = json!("foreign-marker");
        let result = assess(&parent, &worker).unwrap();
        assert_eq!(result["child_playback_observed"], false);
        assert!(!result.to_string().contains("foreign-marker"));
        assert_eq!(result["isolation_verified"], false);
    }

    #[test]
    fn a_console_watch_cannot_be_submitted_as_audio_off() {
        let mut connection = json!({"silent_console_samples":null,"silent_console_unchanged":null});
        assert!(redirection_off(&connection));
        connection["silent_console_watch"] = Value::Null;
        assert!(redirection_off(&connection));
        for watch in [
            json!(super::super::SESSION_WATCH),
            json!(false),
            json!("unknown"),
        ] {
            connection["silent_console_watch"] = watch;
            assert!(!redirection_off(&connection));
            assert_eq!(playback_result(&connection, &Value::Null, true), "unknown");
        }
    }

    #[test]
    fn silent_audio_classification_keeps_ambiguity_and_absent_devices_separate() {
        let no_mic = json!({"active":"no_devices","active_count":0,"console":"absent","communications":"absent","contradictory":false});
        let mut report = json!({"audio":{
            "comparisons":{"render":{"early_vs_parent":{"active":"no_devices"},"late_vs_parent":{"active":"disjoint","console":"disjoint","communications":"disjoint"}}},
            "early":{"capture":no_mic},"disconnected":{"capture":no_mic,"render":no_mic},
            "late":{"capture":no_mic,"render":{"active":"present","active_count":1,"contradictory":false}}
        }});
        let mut connection = json!({"silent_console_samples":35});
        assert_eq!(
            playback_result(
                &json!({"silent_console_samples":null, "silent_console_unchanged":null}),
                &report,
                false
            ),
            "not_requested"
        );
        assert_eq!(
            playback_result(&json!({"silent_console_samples":2}), &report, false),
            "insufficient_samples"
        );
        assert_eq!(playback_result(&connection, &report, false), "unknown");
        connection["silent_console_unchanged"] = json!(false);
        assert_eq!(playback_result(&connection, &report, false), "unknown");
        connection["silent_console_unchanged"] = json!(true);
        assert_eq!(
            playback_result(&connection, &report, false),
            "unconfirmed_render_candidate"
        );
        // Old polling-only observations and interrupted or unknown watches
        // remain useful for device diagnostics but cannot qualify a candidate.
        assert_eq!(
            playback_result(&connection, &report, true),
            "unconfirmed_render_candidate"
        );
        for watch in [
            Value::Null,
            json!(true),
            json!("other"),
            json!({"active":true}),
        ] {
            connection["silent_console_watch"] = watch;
            assert_eq!(
                playback_result(&connection, &report, true),
                "unconfirmed_render_candidate"
            );
        }
        connection["silent_console_watch"] = json!(super::super::SESSION_WATCH);
        let classify = |data: &Value| playback_result(&connection, data, true);
        assert_eq!(classify(&report), "distinct_render_candidate");
        let mut retained = report.clone();
        retained["audio"]["disconnected"]["render"] = report["audio"]["late"]["render"].clone();
        assert_eq!(classify(&retained), "unknown");
        retained["audio"]["comparisons"]["render"]["disconnected_vs_parent"] =
            json!({"active":"disjoint","console":"disjoint","communications":"disjoint"});
        retained["audio"]["comparisons"]["render"]["disconnected_vs_late"] =
            json!({"active":"retained","console":"retained","communications":"retained"});
        assert_eq!(classify(&retained), "distinct_render_candidate");
        retained["audio"]["comparisons"]["render"]["disconnected_vs_late"]["active"] =
            json!("lost");
        assert_eq!(classify(&retained), "unknown");
        retained["audio"]["comparisons"]["render"]["disconnected_vs_parent"]["active"] =
            json!("shared");
        assert_eq!(classify(&retained), "shared_render");
        let mut missing = report.clone();
        missing["audio"]["disconnected"]["render"] = Value::Null;
        assert_eq!(classify(&missing), "unknown");
        report["audio"]["comparisons"]["render"]["early_vs_parent"]["active"] = json!("shared");
        assert_eq!(classify(&report), "shared_render");
        report["audio"]["comparisons"]["render"]["early_vs_parent"]["active"] = json!("no_devices");
        report["audio"]["early"]["capture"]["active"] = json!("present");
        assert_eq!(classify(&report), "unexpected_capture");
        report["audio"]["early"]["capture"] = no_mic;
        report["audio"]["comparisons"]["render"]["late_vs_parent"]["active"] = json!("shared");
        assert_eq!(classify(&report), "shared_render");
        report["audio"]["comparisons"]["render"]["late_vs_parent"]["active"] = json!("unknown");
        assert_eq!(classify(&report), "unknown");
        report["audio"]["late"]["render"] =
            json!({"active":"no_devices","active_count":0,"contradictory":false});
        assert_eq!(classify(&report), "no_render_endpoint");
    }

    #[test]
    fn old_or_malformed_reports_cannot_attest_a_pinned_worker() {
        let (mut parent, worker) = reports();
        for pin in [Value::Null, json!(false), json!("true"), json!(1)] {
            parent["connection"]["consumer_resume"]["worker_process_pinned"] = pin;
            let report = assess(&parent, &worker).unwrap();
            assert_eq!(report["worker_process_pinned"], false);
            assert_eq!(report["consumer_reconnected_to_same_worker"], false);
            assert_eq!(report["isolation_verified"], false);
        }
    }

    #[test]
    fn input_needs_an_owned_window_and_must_not_claim_system_isolation() {
        let mut input = valid_input();
        assert_eq!(
            input_result(&input, true, true),
            "targeted_window_messages_only"
        );
        assert_eq!(input_result(&input, false, true), "not_ready");
        assert_eq!(input_result(&input, true, false), "not_ready");
        let (mut parent, mut worker) = reports();
        worker["input"] = input.clone();
        worker["late_endpoints"] = ready_desktop();
        for count in [Value::Null, json!(0), json!(12), json!(14), json!("13")] {
            parent["connection"]["consumer_resume"]["action_confirmations"] = count;
            assert_eq!(assess(&parent, &worker).unwrap()["input"], "not_ready");
        }
        parent["connection"]["consumer_resume"]["action_confirmations"] = json!(13);
        assert_eq!(
            assess(&parent, &worker).unwrap()["input"],
            "targeted_window_messages_only"
        );
        for field in [
            "system_wide_injection",
            "input_isolation_verified",
            "isolation_verified",
        ] {
            input[field] = json!(true);
            assert_eq!(input_result(&input, true, true), "unconfirmed");
            input[field] = json!(false);
        }
        input["delivery"]["pointer_events"] = json!(2);
        assert_eq!(input_result(&input, true, true), "unconfirmed");
        input["delivery"]["pointer_events"] = json!(3);
        input["guards"]["owned_window_verified"] = json!(false);
        assert_eq!(input_result(&input, true, true), "unconfirmed");
    }

    pub(super) fn ready_desktop() -> Value {
        json!({"elapsed_ms":10277,"desktop":{
            "window_station_interactive":true,"thread_desktop_default":true,
            "input_desktop_available":true,"input_desktop_default":true,
            "thread_on_input_desktop":true,"receives_input":true,"open_input_desktop_hresult":null},
            "session_displays":[{"width":1280,"height":720}]})
    }

    #[test]
    fn monitor_sizes_require_a_confirmed_complete_round_trip() {
        let (mut parent, mut worker) = reports();
        let mut sample = ready_desktop();
        let a = json!({"width":1280, "height":720});
        let b = json!({"width":720, "height":1280});
        sample["session_displays"] = json!([a, b, a]);
        let check = |parent: &Value, worker: &Value| {
            let result = assess(parent, worker).unwrap();
            assert_eq!(result["isolation_verified"], false);
            result["monitor_sizes_agree"] == true
        };
        worker["late_endpoints"] = sample;
        assert!(!check(&parent, &worker));
        worker["late_endpoints"]["monitor_check"] = json!({
            "stable_round_trip":true, "isolation_verified":false, "displays":[b,a,a]
        });
        assert!(check(&parent, &worker));
        for bad in [
            json!([a, b]),
            json!([a, b, b]),
            json!([a, b, {}]),
            json!([]),
            Value::Null,
        ] {
            let mut changed = worker.clone();
            changed["late_endpoints"]["monitor_check"]["displays"] = bad;
            assert!(!check(&parent, &changed));
        }
        for field in ["stable_round_trip", "isolation_verified"] {
            let mut changed = worker.clone();
            changed["late_endpoints"]["monitor_check"][field] = Value::Null;
            assert!(!check(&parent, &changed));
        }
        parent["connection"]["consumer_resume"]["settings_confirmations"] = json!(1);
        assert!(!check(&parent, &worker));
    }

    #[test]
    fn confirmations_alone_cannot_replace_the_live_desktop_sample() {
        let (parent, mut worker) = reports();
        assert_eq!(
            assess(&parent, &worker).unwrap()["settings_worker_confirmed"],
            false
        );
        for (field, value) in [
            ("elapsed_ms", json!(20_001)),
            ("elapsed_ms", json!(9_999)),
            ("session_displays", json!([])),
            ("desktop", Value::Null),
            ("worker_refusal", json!("unavailable")),
        ] {
            let mut late = ready_desktop();
            late[field] = value;
            worker["late_endpoints"] = late;
            let report = assess(&parent, &worker).unwrap();
            assert_eq!(report["settings_worker_confirmed"], false);
            assert_eq!(report["child_audio_off_observed"], false);
            assert_eq!(report["clipboard_sync_settings"], "unconfirmed");
        }
    }

    #[test]
    fn desktop_sample_requires_fresh_default_desktop_and_display() {
        let mut sample = ready_desktop();
        assert!(super::super::input_sample_ready(&sample));
        for field in [
            "window_station_interactive",
            "thread_desktop_default",
            "input_desktop_available",
            "input_desktop_default",
            "thread_on_input_desktop",
            "receives_input",
        ] {
            sample["desktop"][field] = json!(false);
            assert!(!super::super::input_sample_ready(&sample));
            sample["desktop"][field] = json!(true);
        }
        sample["elapsed_ms"] = json!(253);
        assert!(!super::super::input_sample_ready(&sample));
        sample["elapsed_ms"] = json!(10277);
        sample["session_displays"] = json!([]);
        assert!(!super::super::input_sample_ready(&sample));
    }

    #[test]
    fn pattern_requires_resume_owned_window_and_complete_encode() {
        let (mut parent, mut worker) = reports();
        parent["connection"]["consumer_resume"]["action_confirmations"] = json!(10);
        worker["late_endpoints"] = ready_desktop();
        let status = |worker: &Value| {
            assess(&parent, worker).unwrap()["synthetic_window_after_resume"].clone()
        };
        assert_eq!(status(&worker), "missing");
        worker["pattern"] = valid_pattern();
        assert_eq!(status(&worker), "captured_and_encoded");
        for count in [Value::Null, json!(9), json!(11), json!(13), json!("10")] {
            let mut other = parent.clone();
            other["connection"]["consumer_resume"]["action_confirmations"] = count;
            assert_eq!(
                assess(&other, &worker).unwrap()["synthetic_window_after_resume"],
                "unconfirmed_resume"
            );
        }
        worker["input"] = json!({"stage":"complete"});
        assert_eq!(status(&worker), "unconfirmed_resume");
        worker["input"] = Value::Null;
        worker["late_endpoints"]["desktop"]["receives_input"] = json!(false);
        assert_eq!(status(&worker), "unconfirmed_resume");
        worker["late_endpoints"] = ready_desktop();
        worker["consumer_resumed"] = json!(false);
        assert_eq!(status(&worker), "unconfirmed_resume");
        worker["consumer_resumed"] = json!(true);
        worker["pattern"]["encoding"]["frames_encoded"] = json!(3);
        assert_eq!(status(&worker), "capture_only");
        worker["pattern"]["capture"]["owned_window_verified"] = json!(false);
        assert_eq!(status(&worker), "capture_unconfirmed");
    }

    #[test]
    fn rejects_mixed_workers_runs_and_consoles() {
        let (parent, worker) = reports();
        for (field, wrong) in [
            ("run_id", json!("11223344-2222-3333-4444-666677778889")),
            ("session_id", json!(1)),
            ("console_id", json!(3)),
            ("pid", json!(43)),
        ] {
            let mut other = worker.clone();
            other[field] = wrong;
            assert!(assess(&parent, &other).is_err());
        }
        assert!(read(format!("{parent}").as_bytes()).is_err());
        assert!(read(format!("{parent} {worker} null").as_bytes()).is_err());
        assert!(read(std::io::repeat(b' ')).is_err());
    }

    #[test]
    fn retention_is_distinct_from_worker_progress_and_isolation() {
        let (parent, mut worker) = reports();
        let initial = read(format!("{parent}\n{worker}").as_bytes()).unwrap();
        assert_eq!(initial["consumer_reconnected_to_same_worker"], true);
        assert_eq!(initial["worker_progress_after_windows_disconnect"], true);
        assert_eq!(initial["isolation_verified"], false);
        worker["disconnected_ticks"] = json!(1);
        let short = assess(&parent, &worker).unwrap();
        assert_eq!(short["worker_progress_after_windows_disconnect"], false);
        assert_eq!(short["windows_session_retained"], true);
        assert_eq!(short["isolation_verified"], false);
        assert!(!short.to_string().contains("11223344"));
    }

    #[test]
    fn speaker_property_evidence_cannot_repeat_untrusted_text_or_claim_a_clean_run() {
        let mut connection = json!({
            "silent_console_watch": super::super::SPEAKER_PROPERTIES,
            "speaker_property_changes": {"pinned":["name","format"],"other":[],"unknown":["unknown"]}
        });
        assert_eq!(
            speaker_property_changes(&connection),
            Some(json!({"pinned":["format","name"],"other":[],"unknown":["unknown"]}))
        );
        for invalid in [
            json!({"pinned":["private"],"other":[],"unknown":[]}),
            json!({"pinned":["name","name"],"other":[],"unknown":[]}),
            json!({"pinned":[],"other":[],"unknown":[]}),
            json!({"pinned":[1],"other":[],"unknown":[]}),
            json!({"pinned":["name"],"other":[],"unknown":[],"extra":"private"}),
            json!({"pinned":["format"],"unknown":[]}),
            json!({"pinned":vec!["format"; 6],"other":[],"unknown":[]}),
        ] {
            connection["speaker_property_changes"] = invalid;
            assert!(speaker_property_changes(&connection).is_none());
        }
    }
}
