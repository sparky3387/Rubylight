//! Bounded diagnostic playback on an already pinned endpoint. No default
//! device lookup, capture, mixer changes or persistent session.

mod tone;

#[derive(Clone, Copy)]
pub(super) enum Signal<'a> {
    Silent,
    /// Silent only. The caller deliberately ends the provider after the
    /// first sustained refills on the original child device.
    Interrupt(&'a std::sync::atomic::AtomicU64),
    Tone(&'a dyn Fn() -> anyhow::Result<bool>, &'a dyn Fn(f32)),
}

use super::policy;
use windows::core::PCWSTR;

#[derive(Debug)]
struct Stage(&'static str);

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Stage {}

pub(super) fn stage(error: &anyhow::Error) -> &'static str {
    error
        .downcast_ref::<Stage>()
        .map_or("playback_check", |stage| stage.0)
}

// On the remote endpoint Initialize can return this lookup failure even
// after the endpoint and its three default roles are visible. Only that
// pre-buffer error is eligible for a fresh activation on the original pin.
const LOOKUP: &str = "initialize_lookup";

pub(super) fn exercise(
    id: &str,
    signal: Signal<'_>,
    mut progress: impl FnMut(&'static str),
    verify: impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    retry_lookup(
        || {
            play(
                id,
                signal,
                std::time::Duration::from_millis(if matches!(signal, Signal::Interrupt(_)) {
                    2000
                } else {
                    1600
                }),
                &mut progress,
                &verify,
            )
        },
        &verify,
        std::thread::sleep,
    )
}

fn retry_lookup(
    mut attempt: impl FnMut() -> anyhow::Result<()>,
    verify: impl Fn() -> anyhow::Result<()>,
    mut wait: impl FnMut(std::time::Duration),
) -> anyhow::Result<()> {
    let mut delays = [250, 500, 1000].into_iter();
    loop {
        let Err(error) = attempt() else { return Ok(()) };
        let Some(delay) = delays.next().filter(|_| stage(&error) == LOOKUP) else {
            return Err(error);
        };
        // The failed client has been dropped. Never refresh the watch or
        // resolve a replacement endpoint during the wait.
        verify()?;
        wait(std::time::Duration::from_millis(delay));
        verify()?;
    }
}

#[cfg(test)]
pub(super) fn render(
    id: &str,
    duration: std::time::Duration,
    progress: impl FnMut(&'static str),
    verify: impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    play(id, Signal::Silent, duration, progress, verify)
}

fn play(
    id: &str,
    signal: Signal<'_>,
    duration: std::time::Duration,
    mut progress: impl FnMut(&'static str),
    verify: impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::time::{Duration, Instant};
    use windows::{
        Win32::{
            Foundation::{S_FALSE, S_OK},
            Media::Audio::{
                AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
                AUDCLNT_E_ENDPOINT_CREATE_FAILED, AUDCLNT_E_SERVICE_NOT_RUNNING,
                AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_NOPERSIST, AudioSessionStateActive, IAudioClient,
                IAudioRenderClient, IAudioSessionControl, IAudioSessionControl2,
            },
            System::Com::{CLSCTX_ALL, CoCreateGuid, CoTaskMemFree},
        },
        core::Interface,
    };

    verify().context(Stage("identity"))?;
    ensure!(!id.is_empty() && !id.contains('\0') && duration <= Duration::from_secs(2));
    let wide: Vec<_> = id.encode_utf16().chain([0]).collect();
    let enumerator = policy::enumerator().context(Stage("enumerator"))?;
    // SAFETY: the caller retains the pin and COM apartment. The device ID is
    // NUL terminated. The mix format is freed once, including on failure.
    // Only the opt-in burst writes a buffer, always before ReleaseBuffer.
    unsafe {
        let device = enumerator
            .GetDevice(PCWSTR(wide.as_ptr()))
            .context(Stage("device"))?;
        ensure!(policy::device_id(&device)?.eq_ignore_ascii_case(id));
        progress("activate");
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context(Stage("activate"))?;
        // A dedicated child process has no other streams. Let the engine
        // choose its shared buffer and use the process-local session. The
        // endpoint is still selected solely by its pinned ID. The one-buffer
        // console test runs in a shared test binary and needs a fresh GUID.
        let session = if duration.is_zero() {
            Some(CoCreateGuid()?)
        } else {
            None
        };
        let format = client.GetMixFormat().context(Stage("mix_format"))?;
        ensure!(!format.is_null());
        let prepared = (matches!(signal, Signal::Tone(..)))
            .then(|| tone::Burst::prepare(format))
            .transpose();
        progress("initialize");
        let init = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_NOPERSIST,
            if duration.is_zero() { 500_000 } else { 0 },
            0,
            format,
            session.as_ref().map(std::ptr::from_ref),
        );
        CoTaskMemFree(Some(format.cast()));
        if let Err(error) = init {
            let reason = match error.code() {
                AUDCLNT_E_DEVICE_INVALIDATED => "device_invalidated",
                AUDCLNT_E_SERVICE_NOT_RUNNING => "service_unavailable",
                AUDCLNT_E_UNSUPPORTED_FORMAT => "unsupported_format",
                AUDCLNT_E_ENDPOINT_CREATE_FAILED => "endpoint_creation",
                AUDCLNT_E_DEVICE_IN_USE => "device_in_use",
                // Keep the observed remote engine failure separate from
                // device removal, format rejection and unknown driver text.
                code if code.0 as u32 == 0x887c001a => LOOKUP,
                _ => "initialize_failed",
            };
            progress(reason);
            return Err(Stage(reason).into());
        }
        let mut burst = prepared?;
        let meter = if let Signal::Tone(_, observe) = signal {
            use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
            let info: IAudioMeterInformation = device
                .Activate(CLSCTX_ALL, None)
                .context(Stage("tone_meter"))?;
            Some((info, observe))
        } else {
            None
        };
        progress("session_control");
        let control: IAudioSessionControl2 = client
            .GetService::<IAudioSessionControl>()
            .context(Stage("session_control"))?
            .cast()?;
        let render: IAudioRenderClient = client.GetService().context(Stage("render_service"))?;
        let frames = client.GetBufferSize().context(Stage("buffer_size"))?;
        ensure!(frames > 0);
        if let Some(burst) = &burst {
            burst.check_buffer(frames)?;
        }
        progress("prime");
        render.GetBuffer(frames).context(Stage("initial_buffer"))?;
        render
            .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
            .context(Stage("initial_release"))?;
        ensure!(
            client.GetCurrentPadding().context(Stage("padding"))? == frames,
            Stage("initial_padding")
        );
        verify().context(Stage("identity"))?;
        progress("start");
        client.Start().context(Stage("start"))?;
        let check_owner = || -> anyhow::Result<()> {
            let mut pid = 0;
            ensure!(
                (Interface::vtable(&control).GetProcessId)(Interface::as_raw(&control), &mut pid)
                    == S_OK
                    && pid == std::process::id()
                    && control.IsSystemSoundsSession() == S_FALSE
                    && control.GetState().context(Stage("state"))? == AudioSessionStateActive,
                Stage("ownership")
            );
            ensure!(policy::device_id(&device)?.eq_ignore_ascii_case(id));
            Ok(())
        };
        let result = (|| -> anyhow::Result<()> {
            progress("render");
            let start = Instant::now();
            let mut last_check = start;
            let mut child_quiet = start;
            let mut last_meter = start;
            let mut quiet_samples = 0u32;
            // Keep the original WASAPI stream running throughout the silent
            // control. Reopening it could trigger another startup sound.
            let mut until = (!matches!(signal, Signal::Tone(..))).then_some(start + duration);
            while until.is_none_or(|end| Instant::now() < end) {
                ensure!(
                    until.is_some() || start.elapsed() < Duration::from_secs(6),
                    Stage("tone_not_quiet")
                );
                if let Some((info, observe)) = &meter {
                    let peak = info.GetPeakValue().context(Stage("tone_meter"))?;
                    ensure!((0.0..=1.0).contains(&peak), Stage("tone_meter"));
                    if until.is_none() {
                        // The worker has the unconverted endpoint. Any nonzero
                        // reading here must restart the silent control.
                        let now = Instant::now();
                        if peak != 0.0 || now.duration_since(last_meter) > Duration::from_millis(50)
                        {
                            child_quiet = now;
                            quiet_samples = 0;
                        } else {
                            quiet_samples += 1;
                        }
                        last_meter = now;
                    }
                    observe(peak);
                }
                if last_check.elapsed() >= Duration::from_millis(200) {
                    verify().context(Stage("identity"))?;
                    last_check = Instant::now();
                }
                let free = frames
                    .checked_sub(client.GetCurrentPadding().context(Stage("padding"))?)
                    .ok_or_else(|| anyhow::anyhow!("unexpected playback padding"))?;
                if free > 0 {
                    if until.is_none()
                        && let Signal::Tone(permit, _) = signal
                        && start.elapsed() >= Duration::from_secs(3)
                        && quiet_samples >= 30
                        && child_quiet.elapsed() >= Duration::from_millis(1250)
                        && permit().context(Stage("tone_console"))?
                    {
                        verify().context(Stage("identity"))?;
                        check_owner()?;
                        let (info, _) = meter.as_ref().ok_or(Stage("tone_meter"))?;
                        ensure!(
                            info.GetPeakValue().context(Stage("tone_meter"))? == 0.0
                                && last_meter.elapsed() <= Duration::from_millis(50),
                            Stage("tone_not_quiet")
                        );
                        progress("tone_begin");
                        until = Some(Instant::now() + duration);
                    }
                    let samples = burst.as_mut().filter(|b| until.is_some() && !b.finished());
                    if let Signal::Interrupt(events) = signal {
                        ensure!(
                            events.load(std::sync::atomic::Ordering::SeqCst) == 0,
                            Stage("notification")
                        );
                    }
                    let data = render.GetBuffer(free).context(Stage("refill"))?;
                    let flags = if let Some(b) = samples {
                        ensure!(!data.is_null(), Stage("refill"));
                        b.fill(data, free);
                        0
                    } else {
                        AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                    };
                    render
                        .ReleaseBuffer(free, flags)
                        .context(Stage("release"))?;
                    if matches!(signal, Signal::Interrupt(_)) {
                        progress("filled");
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            ensure!(
                burst.as_ref().is_none_or(tone::Burst::finished),
                Stage("tone_incomplete")
            );
            let deadline = until.ok_or(Stage("tone_not_quiet"))? + Duration::from_secs(2);
            progress("drain");
            while client.GetCurrentPadding().context(Stage("padding"))? != 0 {
                ensure!(Instant::now() < deadline, Stage("drain"));
                std::thread::sleep(Duration::from_millis(5));
            }
            check_owner()?;
            verify()
        })();
        progress("stop");
        // A removed device can legitimately reject Stop. Accept only this
        // exact HRESULT, and only in the deliberate interruption exercise.
        // A clean drain, unrelated error or timeout is never a loss signal.
        let stopped = client.Stop();
        if matches!(signal, Signal::Interrupt(_)) {
            let invalidated = |e: &anyhow::Error| {
                e.downcast_ref::<windows::core::Error>()
                    .is_some_and(|e| e.code() == AUDCLNT_E_DEVICE_INVALIDATED)
            };
            if result
                .as_ref()
                .is_err_and(|e| matches!(stage(e), "notification" | "identity") || invalidated(e))
                && stopped
                    .as_ref()
                    .err()
                    .is_none_or(|e| e.code() == AUDCLNT_E_DEVICE_INVALIDATED)
            {
                progress("interrupted");
                return result;
            }
        }
        stopped.context(Stage("stop"))?;
        result?;
    }
    verify()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_lookup_failure_before_render_retries_on_an_unchanged_pin() {
        for succeed in [true, false] {
            let mut attempts = 0;
            let mut waits = Vec::new();
            let checks = Cell::new(0);
            let result = retry_lookup(
                || {
                    attempts += 1;
                    anyhow::ensure!(succeed && attempts == 3, Stage(LOOKUP));
                    Ok(())
                },
                || {
                    checks.set(checks.get() + 1);
                    Ok(())
                },
                |d| waits.push(d.as_millis()),
            );
            assert_eq!(result.is_ok(), succeed);
            assert_eq!(attempts, if succeed { 3 } else { 4 });
            assert_eq!(waits, [250, 500, 1000][..attempts - 1]);
            assert_eq!(checks.get(), 2 * waits.len());
        }
        for stage in [
            "device_invalidated",
            "initialize_failed",
            "identity",
            "start",
            "drain",
        ] {
            assert!(retry_lookup(|| Err(Stage(stage).into()), || panic!(), |_| panic!()).is_err());
        }
        for lost in [1, 2] {
            let calls = Cell::new(0);
            let mut attempts = 0;
            assert!(
                retry_lookup(
                    || {
                        attempts += 1;
                        Err(Stage(LOOKUP).into())
                    },
                    || {
                        calls.set(calls.get() + 1);
                        anyhow::ensure!(calls.get() != lost, "pin retired");
                        Ok(())
                    },
                    |_| {}
                )
                .is_err()
            );
            assert_eq!(attempts, 1);
        }
    }
}
