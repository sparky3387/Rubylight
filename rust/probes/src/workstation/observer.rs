//! A short-lived child-side progress witness. Only reports session state, time
//! and device inventory. An opt-in synthetic window exercises capture after
//! reattachment. It never opens a desktop stream or forwards input.

use super::{
    action_watch::{self, Exercise, Monitor, Watch},
    link::Producer,
};
use anyhow::{Context, Result, ensure};
use butterpollo_win_io::audio_route::workstation::{ChildPlaybackPin, InterruptedPlayback};
use butterpollo_win_io::workstation::clipboard::{
    ClipboardPrivacyWatch, ClipboardRefusal, InputSettingsWatch,
};
use butterpollo_win_io::workstation::identity::{WorkerIdentity, WorkerObservation};
use butterpollo_win_io::workstation::{
    ConnectionStatus, Inventory, ProbeLogon, SessionProtocol, inventory,
};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// Emit one complete line at each milestone. Disconnect or logoff may
/// terminate a child before it can return a final report.
fn emit(phase: &str, data: Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "{}",
        json!({
            "phase":phase, "pid":std::process::id(), "evidence":data,
            "isolation_verified":false
        })
    )?;
    out.flush()?;
    Ok(())
}

pub(super) fn started() -> Result<()> {
    let session = butterpollo_win_io::process::current_session()?;
    let console = butterpollo_win_io::process::console_session();
    ensure!(
        session != 0 && session != console && console != u32::MAX && console != 0,
        "worker requires a distinct remote session"
    );
    emit(
        "worker_started",
        json!({"session_id":session, "console_id":console}),
    )
}

fn worker_state(snapshot: &Inventory, parent: u32, child: u32) -> Result<ConnectionStatus> {
    ensure!(
        parent != 0
            && child != 0
            && child != parent
            && snapshot.console_session_id == Some(parent)
            && snapshot.current_session_id == child
            // The console probe checks its own active logon throughout.
            // A limited child token may only be able to enumerate itself.
            && snapshot.sessions.iter().filter(|s| s.session_id == parent).all(|s|
                s.is_console_session && s.connection_status == ConnectionStatus::Active
                && s.protocol != SessionProtocol::RemoteDesktop),
        "the diagnostic must run in a separate session with its parent still active"
    );
    let entry = snapshot
        .sessions
        .iter()
        .find(|session| session.session_id == child && !session.is_console_session)
        .context("cannot find the diagnostic session")?;
    Ok(match (entry.connection_status, entry.protocol) {
        (ConnectionStatus::Active, SessionProtocol::RemoteDesktop) => ConnectionStatus::Active,
        (ConnectionStatus::Disconnected, _) => ConnectionStatus::Disconnected,
        // WTS can withdraw a protocol or return a transitional state before
        // publishing Disconnected. Never count either as positive evidence.
        _ => ConnectionStatus::Unknown,
    })
}

/// A grace period only for this read-only diagnostic, after verifying the
/// same non-console process and logon. No media or input can use this state.
fn waiting_for_disconnect(
    state: ConnectionStatus,
    elapsed: Duration,
    detached: bool,
) -> Result<bool> {
    if state != ConnectionStatus::Unknown {
        return Ok(false);
    }
    ensure!(
        !detached && elapsed < Duration::from_secs(2),
        "cannot verify the child disconnect transition"
    );
    Ok(true)
}

enum Retired {
    Drained(bool),
    Interrupted(InterruptedPlayback),
}

type RetirementRequest = Receiver<mpsc::SyncSender<Retired>>;

enum Playback {
    /// Ask this same MTA about the original pin when WTS reports a sustained
    /// disconnect. A fresh worker or device query cannot supply the reply.
    Silence(RetirementRequest),
    Interrupt(RetirementRequest),
    Tone(Instant, super::link::ToneGuard),
}

enum Settings {
    Disabled(ClipboardPrivacyWatch),
    InputOnly(InputSettingsWatch),
}

impl Settings {
    fn recheck(&self) -> Result<()> {
        match self {
            Self::Disabled(watch) => watch.recheck(),
            Self::InputOnly(watch) => watch.recheck(),
        }
    }

    fn diagnostic_unchanged(&self) -> bool {
        match self {
            Self::Disabled(watch) => watch.diagnostic_unchanged(),
            Self::InputOnly(watch) => watch.diagnostic_unchanged(),
        }
    }
}

/// Device enumeration can block while RDP removes endpoints. Keep session
/// progress independent and bound the wait for any diagnostic device sample.
fn sample_devices(
    watch: Option<(
        WorkerObservation,
        Instant,
        Option<Monitor>,
        Option<Playback>,
    )>,
    preserve_settings: bool,
) -> Result<Receiver<Value>> {
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("workstation-inventory".into())
        .spawn(move || {
            // Register before enumeration so even a short route change during
            // the independent inventory invalidates the observation. Failure
            // to acquire a pin must not suppress a negative device report.
            let worker = watch.as_ref().map(|(worker, _, _, _)| worker);
            let clipboard = worker
                .map(|worker| {
                    if preserve_settings {
                        InputSettingsWatch::observe(worker).map(Settings::InputOnly)
                    } else {
                        ClipboardPrivacyWatch::observe(worker).map(Settings::Disabled)
                    }
                })
                .transpose();
            let mut refusal = clipboard.as_ref().err().map(ClipboardRefusal::classify);
            let clipboard = clipboard.ok().flatten();
            let pin = worker.and_then(|w| ChildPlaybackPin::observe(w).ok());
            let off = pin
                .as_ref()
                .is_some_and(ChildPlaybackPin::observing_audio_off);
            let render = pin.as_ref().filter(|_| !off);
            if let Ok(mut evidence) = super::endpoints::observe_with_playback(render) {
                if let Some((worker, started, monitor, speakers)) = watch {
                    if let Some(Playback::Interrupt(trigger)) = speakers {
                        // The observer's second confirmation is now the
                        // in-flight marker. Do not fabricate the ordinary
                        // post-drain audio or clipboard checks in this mode.
                        if let Some(pin) = pin {
                            let mut reply = None;
                            let cutoff = pin.exercise_interruption(
                                || send.try_send(evidence).is_ok(),
                                || {
                                    reply = trigger.recv_timeout(Duration::from_secs(12)).ok();
                                    reply.is_some()
                                },
                            );
                            if let (Ok(cutoff), Some(reply)) = (cutoff, reply) {
                                let _ = reply.try_send(Retired::Interrupted(cutoff));
                            }
                        }
                        return;
                    }
                    let mut retirement = None;
                    if let Some(playback) = speakers {
                        let mut tone_start = None;
                        let mut progress = |stage: &'static str| {
                            if stage == "tone_begin"
                                && let Playback::Tone(origin, _) = playback
                            {
                                tone_start = Some(origin.elapsed().as_millis());
                            }
                            let _ = emit(
                                "speaker_step",
                                json!({"stage":stage,"elapsed_ms":started.elapsed().as_millis()}),
                            );
                        };
                        // Retain only per-second maxima from the verified child output.
                        let child_peaks = std::cell::Cell::new([0.0f32; 16]);
                        let result = render.map(|pin| match playback {
                            Playback::Interrupt(_) => unreachable!(),
                            Playback::Silence(_) => pin.exercise_silence(&mut progress),
                            Playback::Tone(origin, ref guard) => {
                                let result = pin.exercise_tone(
                                    &mut progress,
                                    || guard.check(),
                                    || guard.permit(),
                                    |peak| {
                                        let mut peaks = child_peaks.get();
                                        if let Some(slot) =
                                            peaks.get_mut(origin.elapsed().as_secs() as usize)
                                        {
                                            *slot = slot.max(peak);
                                            child_peaks.set(peaks);
                                        }
                                    },
                                );
                                guard.finish().and(result)
                            }
                        });
                        let success = matches!(result, Some(Ok(())));
                        match playback {
                            Playback::Interrupt(_) => unreachable!(),
                            Playback::Silence(trigger) => {
                                evidence["speaker_silence"] = json!(success);
                                if success {
                                    retirement = Some(trigger);
                                }
                            }
                            Playback::Tone(..) => {
                                evidence["child_peak_by_second"] = json!(child_peaks.get());
                                evidence["speaker_tone"] = json!(success);
                                evidence["tone_start_ms"] = json!(tone_start);
                            }
                        }
                        if let Some(Err(error)) = result {
                            evidence["speaker_refusal"] =
                                json!(ChildPlaybackPin::exercise_refusal(&error));
                        }
                    }
                    let [audio, privacy] = super::assess::watch_routes(
                        || {
                            pin.as_ref()?.recheck().ok()?;
                            u64::try_from(started.elapsed().as_millis()).ok()
                        },
                        || {
                            if let Err(error) = clipboard.as_ref()?.recheck() {
                                refusal = Some(ClipboardRefusal::classify(&error));
                                return None;
                            }
                            u64::try_from(started.elapsed().as_millis()).ok()
                        },
                        std::thread::sleep,
                    );
                    let field = if off {
                        "audio_off_watch"
                    } else {
                        "playback_watch"
                    };
                    evidence[field] = audio;
                    evidence[if preserve_settings {
                        "input_settings_watch"
                    } else {
                        "clipboard_watch"
                    }] = privacy;
                    if let Some(reason) = refusal {
                        evidence["clipboard_refusal"] = json!(reason.code());
                    }
                    let displays = worker.display_geometry().ok();
                    evidence["monitor_check"] = json!({
                        "stable_round_trip": displays.is_some(),
                        "displays": displays,
                        "isolation_verified": false
                    });
                    // Report failed settings independently. Only the original
                    // subscriptions can serve the subsequent exercise.
                    if send.send(evidence).is_err() {
                        return;
                    }
                    if off
                        && let (Some(monitor), Some(audio), Some(privacy)) =
                            (monitor, pin.as_ref(), clipboard.as_ref())
                    {
                        monitor.serve(|| {
                            action_watch::check_both(
                                || audio.diagnostic_unchanged(),
                                || privacy.diagnostic_unchanged(),
                                || audio.recheck().is_ok() && audio.observing_audio_off(),
                                || privacy.recheck().is_ok(),
                            )
                        });
                    } else if let (Some(trigger), Some(pin)) = (retirement, pin)
                        && pin.recheck().is_ok()
                        && let Ok(reply) = trigger.recv_timeout(Duration::from_secs(30))
                        && let Ok(notified) = pin.inspect_render_retirement()
                    {
                        let _ = reply.try_send(Retired::Drained(notified));
                    }
                } else {
                    let _ = send.send(evidence);
                }
            }
        })?;
    Ok(receive)
}

/// Only an exercise can use this type. Settings and reconnect checks retain
/// their independent console counts. The producer moves with the exercise,
/// while neither COM subscription ever crosses a thread boundary.
pub(super) struct GuardedLink {
    producer: Producer,
    watch: Watch,
}

impl GuardedLink {
    pub(super) fn check_live(&self) -> Result<()> {
        self.producer.check_live()
    }

    pub(super) fn verify_child(&self, parent: u32, child: u32) -> Result<()> {
        self.watch
            .confirm(|| self.producer.verify_child(parent, child))?;
        self.check_live()
    }

    pub(super) fn verify_observation(&self, observation: &WorkerObservation) -> Result<()> {
        self.watch
            .confirm(|| self.producer.verify_observation(observation))?;
        self.check_live()
    }
}

/// The external test harness starts this fixed command in the observed child
/// with a limited interactive token. Never accept a command or credentials.
pub(super) fn run(
    before: &Inventory,
    link: Option<(u32, String)>,
    test: super::WorkerTest,
) -> Result<Value> {
    use super::WorkerTest;
    let mode = super::link::requested()?;
    let paired = mode.is_some();
    let preserve_settings = std::env::var_os("RUBYLIGHT_WORKSTATION_INPUT_SETTINGS").is_some();
    ensure!(
        !preserve_settings
            || (mode == Some(super::assess::isolation::Mode::Input)
                && std::env::var("RUBYLIGHT_WORKSTATION_INPUT_SETTINGS").as_deref()
                    == Ok("preserve")),
        "settings stability check is for paired input only"
    );
    ensure!(
        !paired || test == WorkerTest::Inventory && link.is_some(),
        "paired trial requires a dedicated linked worker"
    );
    let mut trial = Value::Null;
    let pattern = test == WorkerTest::Pattern;
    let input = test == WorkerTest::Input;
    let tone = test == WorkerTest::Tone;
    let inspect_focus = test == WorkerTest::InspectFocus;
    let child = before.current_session_id;
    let parent = before.console_session_id.context("missing console")?;
    ensure!(
        worker_state(before, parent, child)? == ConnectionStatus::Active,
        "child already disconnected"
    );
    let worker = ProbeLogon::observe(child).context("unknown diagnostic logon")?;
    ensure!(
        !butterpollo_win_io::process::elevated()?,
        "diagnostic requires a limited user token"
    );
    let run_id = link.as_ref().map(|(_, id)| id.clone());
    let mut producer = link
        .map(|(pid, id)| Producer::new(&id, pid, parent))
        .transpose()?;
    let mut attention = inspect_focus.then(Vec::new);
    let mut confirm = |link: &Producer, observation: &WorkerObservation| -> Result<()> {
        ensure!(
            inspect_focus == link.inspect_focus(),
            "focus observation requires both local opt-ins"
        );
        let before = inspect_focus.then(|| super::attention::Sample::capture(child));
        link.verify_observation(observation)?;
        if let (Some(samples), Some(before)) = (&mut attention, before) {
            samples.push(before.finish(super::attention::Sample::capture(child)));
            link.check_live()?;
        }
        Ok(())
    };
    let mut resumed = false;
    let mut pattern_job = None;
    let mut media = Value::Null;
    let mut input_result = Value::Null;
    let started = Instant::now();
    emit("child_active", json!({"session_id":child}))?;
    let mut device_sample = sample_devices(None, false)?;
    let mut retirement: Option<mpsc::SyncSender<mpsc::SyncSender<Retired>>> = None;
    let retired;
    let mut resampled = false;
    let mut settings_worker: Option<WorkerObservation> = None;
    let mut settings_refusal = None;
    let mut settings_confirmed = false;
    let mut watch = None;
    let mut watch_report = Value::Null;
    let mut early = None;
    let mut late = None;
    let mut ticks = 0u32;
    let mut detached = None;
    let mut transition = None;
    let after;
    let progress_ms;
    let mut detached_ticks = 0u32;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        ensure!(
            started.elapsed() < Duration::from_secs(40),
            "no bounded disconnect observed"
        );
        ensure!(worker.unchanged(), "diagnostic logon changed");
        ticks += 1;
        let snapshot = inventory()?;
        let state = worker_state(&snapshot, parent, child)?;
        if waiting_for_disconnect(
            state,
            transition.map_or(Duration::ZERO, |start: Instant| start.elapsed()),
            detached.is_some(),
        )? {
            transition.get_or_insert_with(Instant::now);
            let entry = snapshot
                .sessions
                .iter()
                .find(|item| item.session_id == child);
            emit(
                "transition_pending",
                json!({
                    "elapsed_ms":started.elapsed().as_millis(),
                    "status_code":entry.map(|item| item.connection_status_code),
                    "protocol":entry.and_then(|item| item.protocol_type),
                }),
            )?;
            continue;
        }
        ensure!(
            state != ConnectionStatus::Active || transition.is_none(),
            "child became active again during disconnect"
        );
        if ticks % 4 == 1 || state == ConnectionStatus::Disconnected {
            emit(
                "progress",
                json!({"state":state, "ticks":ticks, "elapsed_ms":started.elapsed().as_millis()}),
            )?;
        }
        if state == ConnectionStatus::Disconnected {
            let since = detached.get_or_insert_with(Instant::now);
            detached_ticks += 1;
            if since.elapsed() >= Duration::from_secs(3) && detached_ticks >= 9 {
                progress_ms = since.elapsed().as_millis();
                emit(
                    "disconnected_progress",
                    json!({"elapsed_ms":since.elapsed().as_millis(),"ticks":detached_ticks}),
                )?;
                let (reply, result) = mpsc::sync_channel(1);
                let requested = retirement
                    .take()
                    .is_some_and(|trigger| trigger.try_send(reply).is_ok());
                let limit = Instant::now() + Duration::from_secs(2);
                after = sample_devices(None, false)?
                    .recv_timeout(limit.saturating_duration_since(Instant::now()))
                    .ok();
                retired = if requested {
                    result
                        .recv_timeout(limit.saturating_duration_since(Instant::now()))
                        .ok()
                } else {
                    None
                };
                ensure!(
                    worker.unchanged()
                        && worker_state(&inventory()?, parent, child)?
                            == ConnectionStatus::Disconnected,
                    "disconnected session changed during device observation"
                );
                break;
            }
        } else {
            ensure!(
                detached.is_none(),
                "child reconnected during detached observation"
            );
            if let Some(link) = &mut producer
                && link.tick(ticks)?
            {
                resumed = true;
                emit(
                    "consumer_resumed",
                    json!({"ticks":ticks,"elapsed_ms":started.elapsed().as_millis()}),
                )?;
            }
            if let Ok(mut devices) = device_sample.try_recv() {
                if let Some(observation) = settings_worker.take() {
                    confirm(producer.as_ref().context("missing consumer")?, &observation)?;
                    settings_confirmed = true;
                } else if let Some(reason) = settings_refusal {
                    devices["worker_refusal"] = json!(reason);
                }
                devices["elapsed_ms"] = json!(started.elapsed().as_millis());
                emit("active_endpoints", devices.clone())?;
                if resampled {
                    late = Some(devices);
                } else {
                    early = Some(devices);
                }
            }
            // OpenInputDesktop may be denied at logon. Wait for the second
            // observation and require a fresh live session and an unchanged
            // provider, independently of any sampled desktop name.
            if (input || pattern || paired)
                && trial.is_null()
                && resumed
                && input_result.is_null()
                && pattern_job.is_none()
                && media.is_null()
                && let Some(devices) = late.as_ref()
            {
                let link = producer
                    .as_ref()
                    .context("diagnostic requires a live consumer")?;
                link.check_live()?;
                let ready = settings_confirmed
                    && super::assess::exercise_sample_ready(devices, preserve_settings)
                    && watch.is_some()
                    && worker.unchanged()
                    && super::endpoints::receives_input() == Some(true);
                if !ready {
                    drop(watch.take());
                    if paired {
                        trial = json!({"status":"not_ready"});
                    } else if pattern {
                        media = json!({"status":"not_ready"});
                        emit("pattern_result", media.clone())?;
                    } else {
                        input_result = json!({"status":"not_ready"});
                        emit("input_result", input_result.clone())?;
                    }
                    continue;
                }
                let guarded = GuardedLink {
                    producer: producer.take().context("missing consumer")?,
                    watch: watch.take().context("missing action watch")?,
                };
                if paired {
                    guarded.verify_child(parent, child)?;
                    trial = guarded.producer.paired_trial(parent, child)?;
                    guarded.verify_child(parent, child)?;
                    watch_report = guarded.watch.finish();
                    if preserve_settings {
                        watch_report["mode"] = json!("audio_off_settings_unchanged");
                    }
                    producer = Some(guarded.producer);
                    emit("paired_trial", trial.clone())?;
                    continue;
                }
                if pattern {
                    // This thread continues observing WTS progress independently
                    // of WGC and the encoder. Only the pattern thread may use the
                    // confirmation link until it returns it with the result.
                    let (send, receive) = mpsc::sync_channel(1);
                    std::thread::Builder::new()
                        .name("workstation-test-pattern".into())
                        .spawn(move || {
                            let report = super::pattern::run_child(parent, child, &guarded)
                                .unwrap_or_else(
                                    |error| json!({"status":"failed","stage":error.to_string()}),
                                );
                            let _ = send.send((guarded.producer, report, guarded.watch.finish()));
                        })?;
                    pattern_job = Some(receive);
                    continue;
                }
                // run exposes only fixed stage codes on failure.
                input_result = super::input::run(parent, child, &guarded)
                    .unwrap_or_else(|error| json!({"status":"refused","stage":error.to_string()}));
                ensure!(
                    worker.unchanged()
                        && worker_state(&inventory()?, parent, child)? == ConnectionStatus::Active,
                    "the child session changed during the input check"
                );
                guarded.check_live()?;
                watch_report = guarded.watch.finish();
                producer = Some(guarded.producer);
                emit("input_result", input_result.clone())?;
            }
            if let Some(job) = &pattern_job {
                match job.try_recv() {
                    Ok((link, result, checks)) => {
                        link.check_live()?;
                        ensure!(
                            worker.unchanged()
                                && worker_state(&inventory()?, parent, child)?
                                    == ConnectionStatus::Active,
                            "the child session changed during the picture check"
                        );
                        producer = Some(link);
                        watch_report = checks;
                        emit("pattern_result", result.clone())?;
                        media = result;
                        pattern_job = None;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => anyhow::bail!("picture check stopped"),
                    Err(mpsc::TryRecvError::Empty) => (),
                }
            }
            // An active WTS session can be visible before its shell and endpoints
            // are ready. Resample once, independently of the first device query.
            if !resampled && started.elapsed() >= Duration::from_secs(10) {
                resampled = true;
                // Bracket the entire watch with fresh agreement on both
                // logons and the original worker. Keep the two-confirmation
                // prefix separate from every per-action input confirmation.
                let observation = if resumed {
                    let link = producer.as_ref().context("missing consumer")?;
                    link.check_live()?;
                    match WorkerObservation::capture(parent, child) {
                        Ok(observation) => {
                            ensure!(tone == link.tone(), "tone requires both local opt-ins");
                            confirm(link, &observation)?;
                            let playback = if tone {
                                Some(Playback::Tone(Instant::now(), link.tone_guard()?))
                            } else {
                                link.speakers().then(|| {
                                    let (trigger, request) = mpsc::sync_channel(1);
                                    retirement = Some(trigger);
                                    if link.interrupt() {
                                        Playback::Interrupt(request)
                                    } else {
                                        Playback::Silence(request)
                                    }
                                })
                            };
                            settings_worker = Some(observation.clone());
                            let monitor = if input || pattern || paired {
                                let exercise = if paired {
                                    Exercise::Paired
                                } else if input {
                                    Exercise::Input
                                } else {
                                    Exercise::Pattern
                                };
                                let (client, monitor) = action_watch::pair(exercise);
                                watch = Some(client);
                                Some(monitor)
                            } else {
                                None
                            };
                            ensure!(
                                !link.speakers() || !(input || pattern || paired),
                                "mixed speaker probe"
                            );
                            Some((observation, started, monitor, playback))
                        }
                        Err(error) => {
                            settings_refusal =
                                Some(WorkerIdentity::refusal(&error).unwrap_or("worker_unknown"));
                            None
                        }
                    }
                } else {
                    None
                };
                device_sample = sample_devices(observation, preserve_settings)?;
            }
        }
    }
    let (render_retirement, interruption) = match retired {
        Some(Retired::Drained(notified)) => (
            Some(json!({
                "version":1,"notified":notified,"refusals":2,
                "audio_off":true,"isolation_verified":false
            })),
            None,
        ),
        Some(Retired::Interrupted(end)) => {
            let ms = |at: Instant| at.saturating_duration_since(started).as_millis();
            (
                None,
                Some(json!({
                    "version":1,"notified":true,"refusals":2,"audio_off":true,
                    "started_ms":ms(end.started),"offered_ms":ms(end.offered),
                    "last_write_ms":ms(end.last_write),"stopped_ms":ms(end.stopped),
                    "isolation_verified":false
                })),
            )
        }
        None => (None, None),
    };
    Ok(json!({
        "scope": "progress_evidence_only", "consumer_resumed":resumed,
        "session_id": child, "console_id": parent, "pid": std::process::id(),
        "elapsed_ms": started.elapsed().as_millis(), "ticks": ticks,
        "disconnected_ticks": detached_ticks,
        "disconnected_ms": progress_ms, "run_id":run_id, "pattern":media, "input":input_result,
        "action_watch": watch_report, "passive_focus": attention, "paired_trial":trial,
        "render_retirement": render_retirement,
        "interrupted_playback": interruption,
        "early_endpoints":early, "late_endpoints":late, "disconnected_endpoints": after, "isolation_verified": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_win_io::workstation::SessionInfo;

    #[test]
    fn workstation_worker_cannot_land_on_the_console_or_a_replacement_session() {
        let session = |id, console| SessionInfo {
            session_id: id,
            connection_status: ConnectionStatus::Active,
            connection_status_code: 0,
            protocol: if console {
                SessionProtocol::Console
            } else {
                SessionProtocol::RemoteDesktop
            },
            protocol_type: Some(if console { 0 } else { 2 }),
            is_console_session: console,
            belongs_to_console_account: None,
        };
        let mut snapshot = Inventory {
            console_session_id: Some(1),
            current_session_id: 2,
            child_sessions_enabled: Some(true),
            child_session_id: None,
            child_session_id_known: false,
            sessions: vec![session(1, true), session(2, false)],
        };
        assert_eq!(
            worker_state(&snapshot, 1, 2).unwrap(),
            ConnectionStatus::Active
        );
        snapshot.sessions[1].connection_status = ConnectionStatus::Disconnected;
        assert_eq!(
            worker_state(&snapshot, 1, 2).unwrap(),
            ConnectionStatus::Disconnected
        );
        snapshot.current_session_id = 1;
        assert!(worker_state(&snapshot, 1, 2).is_err());
        assert!(worker_state(&snapshot, 1, 1).is_err());
        snapshot.current_session_id = 2;
        snapshot.console_session_id = Some(2);
        assert!(worker_state(&snapshot, 1, 2).is_err());
        snapshot.console_session_id = Some(1);
        snapshot.sessions.remove(0);
        assert_eq!(
            worker_state(&snapshot, 1, 2).unwrap(),
            ConnectionStatus::Disconnected
        );
        snapshot.sessions[0].connection_status = ConnectionStatus::Active;
        snapshot.sessions[0].protocol = SessionProtocol::Unknown;
        assert_eq!(
            worker_state(&snapshot, 1, 2).unwrap(),
            ConnectionStatus::Unknown
        );
    }

    #[test]
    fn workstation_protocol_loss_before_disconnected_is_never_counted_as_progress() {
        let pending = ConnectionStatus::Unknown;
        assert!(waiting_for_disconnect(pending, Duration::from_millis(192), false).unwrap());
        assert!(
            !waiting_for_disconnect(
                ConnectionStatus::Disconnected,
                Duration::from_millis(250),
                false
            )
            .unwrap()
        );
        assert!(waiting_for_disconnect(pending, Duration::from_secs(2), false).is_err());
        assert!(waiting_for_disconnect(pending, Duration::ZERO, true).is_err());
    }
}
