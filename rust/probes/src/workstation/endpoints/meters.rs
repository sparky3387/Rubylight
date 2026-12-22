//! Peak levels on the original console render endpoints only. No loopback
//! audio streams, volume interfaces, endpoint names or audio samples.

use super::super::peaks::Levels;
use super::{AudioStage, ComGuard, endpoint_digest, endpoint_id};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};
use windows::Win32::{
    Media::Audio::{
        DEVICE_STATE_ACTIVE, Endpoints::IAudioMeterInformation, IMMDeviceEnumerator,
        MMDeviceEnumerator, eRender,
    },
    System::Com::{CLSCTX_ALL, CoCreateInstance},
};

enum Command {
    Arm(mpsc::SyncSender<()>),
    Permit(mpsc::SyncSender<bool>),
    Finish,
}

/// The consumer owns the only sender. Losing it also ends the observation.
pub(crate) struct Meters {
    commands: mpsc::Sender<Command>,
    report: mpsc::Receiver<Result<Value>>,
}

impl Meters {
    pub fn start(outputs: BTreeSet<String>, target: String) -> Result<Self> {
        ensure!(
            outputs.len() >= 2 && outputs.contains(&target),
            AudioStage("meter_outputs")
        );
        let (commands, rx) = mpsc::channel();
        let (tx, report) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("workstation-output-meters".into())
            .spawn(move || {
                let _ = tx.send(measure(outputs, target, rx));
            })?;
        Ok(Self { commands, report })
    }

    /// The child is waiting for its first settings confirmation. Do not
    /// authorize playback without a fresh quiet sample and a quiet baseline.
    pub fn arm(&self) -> Result<()> {
        let (send, ready) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Arm(send))
            .map_err(|_| AudioStage("meter_unavailable"))?;
        ready
            .recv_timeout(Duration::from_millis(450))
            .map_err(|_| AudioStage("meter_baseline"))?;
        Ok(())
    }

    /// Each request is answered only after a fresh sample across all outputs.
    pub fn permit(&self) -> Result<bool> {
        let (send, ready) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Permit(send))
            .map_err(|_| AudioStage("meter_unavailable"))?;
        ready
            .recv_timeout(Duration::from_millis(150))
            .map_err(|_| AudioStage("meter_lost").into())
    }

    pub fn check(&self) -> Result<()> {
        match self.report.try_recv() {
            Err(TryRecvError::Empty) => Ok(()),
            Ok(Err(e)) => Err(e),
            _ => Err(AudioStage("meter_lost").into()),
        }
    }

    pub fn finish(self) -> Result<Value> {
        self.commands
            .send(Command::Finish)
            .map_err(|_| AudioStage("meter_lost"))?;
        self.report
            .recv_timeout(Duration::from_secs(1))
            .map_err(|_| AudioStage("meter_lost"))?
    }
}

fn open(
    mut expected: BTreeSet<String>,
    target: &str,
) -> Result<Vec<(bool, IAudioMeterInformation)>> {
    // SAFETY: this thread retains its own MTA until all meters are dropped.
    // Enumerate only active output devices. Match the entire pre-login set,
    // including exactly one endpoint selected by the original speaker pin.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let count = devices.GetCount()?;
        ensure!(count as usize == expected.len());
        let mut meters = Vec::new();
        for index in 0..count {
            let device = devices.Item(index)?;
            let id = endpoint_digest(&endpoint_id(&device).ok_or(AudioStage("meter_device"))?);
            ensure!(expected.remove(&id));
            meters.push((id == target, device.Activate(CLSCTX_ALL, None)?));
        }
        Ok(meters)
    }
}

fn measure(
    outputs: BTreeSet<String>,
    target: String,
    commands: mpsc::Receiver<Command>,
) -> Result<Value> {
    let com = ComGuard::acquire().map_err(|_| AudioStage("meter_apartment"))?;
    ensure!(com.owned, AudioStage("meter_apartment"));
    let meters = open(outputs, &target).map_err(|_| AudioStage("meter_outputs"))?;
    let started = Instant::now();
    let mut previous = started;
    let mut max_gap = Duration::ZERO;
    let mut armed: Option<Instant> = None;
    let mut baseline = 0u32;
    let mut levels = Levels::default();
    loop {
        let mut peaks = [0.0f32; 2];
        for (selected, meter) in &meters {
            // SAFETY: the interface remains on the thread that opened it.
            let value = unsafe { meter.GetPeakValue() }.map_err(|_| AudioStage("meter_read"))?;
            ensure!((0.0..=1.0).contains(&value), AudioStage("meter_read"));
            let level = &mut peaks[*selected as usize];
            *level = level.max(value);
        }
        let now = Instant::now();
        ensure!(
            now.duration_since(started) < Duration::from_secs(30),
            AudioStage("meter_timeout")
        );
        max_gap = max_gap.max(now.duration_since(previous));
        previous = now;
        if let Some(origin) = armed {
            levels.sample(now.duration_since(origin), peaks);
        } else {
            ensure!(peaks == [0.0, 0.0], AudioStage("meter_not_idle"));
            baseline += 1;
        }
        match commands.try_recv() {
            Ok(Command::Arm(ready)) => {
                ensure!(
                    armed.is_none()
                        && baseline >= 20
                        && started.elapsed() >= Duration::from_millis(500)
                        && max_gap <= Duration::from_millis(50),
                    AudioStage("meter_baseline")
                );
                armed = Some(now);
                ready.send(()).map_err(|_| AudioStage("meter_lost"))?;
            }
            Ok(Command::Permit(ready)) => {
                ensure!(armed.is_some(), AudioStage("meter_unarmed"));
                ready
                    .send(levels.permit(max_gap)?)
                    .map_err(|_| AudioStage("meter_lost"))?;
            }
            Ok(Command::Finish) => {
                let origin = armed.ok_or(AudioStage("meter_unarmed"))?;
                return Ok(levels.report(
                    meters.len(),
                    baseline,
                    origin.duration_since(started),
                    max_gap,
                ));
            }
            Err(TryRecvError::Disconnected) => return Err(AudioStage("meter_lost").into()),
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(3)),
        }
    }
}
