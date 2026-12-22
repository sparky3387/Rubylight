//! Read-only master, per-channel volume and mute checks on the original console outputs.
//! A notification alone cannot identify which control changed.

use super::{AudioStage, endpoint_digest, endpoint_id};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use windows::{
    Win32::{
        Media::Audio::{
            AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE_ACTIVE,
            Endpoints::{
                IAudioEndpointVolume, IAudioEndpointVolumeCallback,
                IAudioEndpointVolumeCallback_Impl,
            },
            IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::implement,
};

#[implement(IAudioEndpointVolumeCallback)]
struct Listener {
    notified: Arc<AtomicBool>,
}

impl IAudioEndpointVolumeCallback_Impl for Listener_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        self.notified.store(true, Ordering::Release);
        Ok(())
    }
}

// A channel can move without changing the master. Keep levels only in
// memory, and bound the number of COM calls even for a faulty driver.
#[derive(Clone, Copy, PartialEq)]
struct Reading {
    muted: bool,
    master: f32,
    count: u32,
    channels: [f32; 32],
}

impl Reading {
    fn read(volume: &IAudioEndpointVolume) -> Option<Self> {
        // SAFETY: All getters use the original interface on its acquiring MTA.
        unsafe {
            let mut channels = [0.0; 32];
            let count = volume.GetChannelCount().ok()?;
            if count == 0 {
                return None;
            }
            for (index, level) in channels.get_mut(..count as usize)?.iter_mut().enumerate() {
                *level = volume.GetChannelVolumeLevelScalar(index as u32).ok()?;
            }
            Some(Self {
                muted: volume.GetMute().ok()?.as_bool(),
                master: volume.GetMasterVolumeLevelScalar().ok()?,
                count,
                channels,
            })
        }
    }

    fn valid(&self) -> bool {
        (0.0..=1.0).contains(&self.master) && self.channels.iter().all(|v| (0.0..=1.0).contains(v))
    }
}

struct Output {
    volume: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
    group: usize,
    baseline: Option<Reading>,
}

#[derive(Default)]
struct Group {
    notified: Arc<AtomicBool>,
    changed: bool,
    failed: bool,
}

impl Group {
    fn observe(&mut self, baseline: &mut Option<Reading>, pair: [Option<Reading>; 2]) {
        for reading in pair {
            // The inclusive range also rejects infinities and NaN. Compare
            // each observation exactly, even if the second reverses a change.
            if let Some(value) = reading.filter(Reading::valid) {
                self.changed |= *baseline.get_or_insert(value) != value;
            } else {
                self.failed = true;
            }
        }
    }

    fn status(&self) -> &'static str {
        if self.failed {
            "unknown"
        } else if self.changed {
            "changed"
        } else if self.notified.load(Ordering::Acquire) {
            "notified"
        } else {
            "unchanged"
        }
    }
}

pub(super) struct VolumeWatch {
    outputs: Vec<Output>,
    groups: [Group; 2], // other, selected
    checks: u32,
}

impl VolumeWatch {
    pub fn acquire(outputs: &BTreeSet<String>, selected: &str) -> Result<Self> {
        ensure!(
            (2..=256).contains(&outputs.len()) && outputs.contains(selected),
            AudioStage("volume_outputs")
        );
        let mut watch = Self {
            outputs: Vec::with_capacity(outputs.len()),
            groups: Default::default(),
            checks: 0,
        };
        watch
            .subscribe(outputs.clone(), selected)
            .map_err(|_| AudioStage("volume_outputs"))?;
        // All listeners must be live before the first baseline read.
        watch.sample();
        ensure!(
            watch.groups.iter().all(|g| !g.failed && !g.changed),
            AudioStage("volume_baseline")
        );
        Ok(watch)
    }

    fn subscribe(&mut self, mut expected: BTreeSet<String>, selected: &str) -> Result<()> {
        // SAFETY: ConsoleAudio owns the MTA through teardown. Each successful
        // registration goes straight into the watch, including on partial setup.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = devices.GetCount()?;
            ensure!(count as usize == expected.len());
            for index in 0..count {
                let device = devices.Item(index)?;
                let id =
                    endpoint_digest(&endpoint_id(&device).ok_or(AudioStage("volume_outputs"))?);
                ensure!(expected.remove(&id));
                let group = usize::from(id == selected);
                let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
                let callback: IAudioEndpointVolumeCallback = Listener {
                    notified: self.groups[group].notified.clone(),
                }
                .into();
                volume.RegisterControlChangeNotify(&callback)?;
                self.outputs.push(Output {
                    volume,
                    callback,
                    group,
                    baseline: None,
                });
            }
        }
        Ok(())
    }

    pub fn sample(&mut self) {
        for output in &mut self.outputs {
            let read = || Reading::read(&output.volume);
            self.groups[output.group].observe(&mut output.baseline, [read(), read()]);
        }
        self.checks = self.checks.saturating_add(1);
    }

    fn close(&mut self) {
        for output in self.outputs.drain(..) {
            // SAFETY: Each listener is unregistered once on its original
            // interface while both COM references are still live.
            let result = unsafe {
                output
                    .volume
                    .UnregisterControlChangeNotify(&output.callback)
            };
            self.groups[output.group].failed |= result.is_err();
        }
    }

    pub fn finish(mut self) -> Value {
        self.sample();
        let outputs = self.outputs.len() as u32;
        self.close();
        let [other, selected] = &self.groups;
        json!({
            "version": 2, "outputs": outputs, "checks": self.checks,
            "per_channel": true,
            "selected": selected.status(), "other": other.status(),
            "isolation_verified": false,
        })
    }
}

impl Drop for VolumeWatch {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(muted: bool, master: f32) -> Reading {
        Reading {
            muted,
            master,
            count: 2,
            channels: [0.0; 32],
        }
    }

    #[test]
    fn notifications_and_reverted_changes_are_distinct() {
        let baseline = reading(false, 0.5);
        let original = Some(baseline);
        let mut balance = baseline;
        balance.channels[1] = 0.2;
        for changed in [
            reading(true, 0.5),
            reading(false, 0.5_f32.next_up()),
            balance,
            Reading {
                count: 1,
                ..baseline
            },
        ] {
            let mut group = Group::default();
            let mut baseline = None;
            group.observe(&mut baseline, [original; 2]);
            assert_eq!(group.status(), "unchanged");
            let callback: IAudioEndpointVolumeCallback = Listener {
                notified: group.notified.clone(),
            }
            .into();
            // SAFETY: This in-memory handler ignores its payload entirely.
            unsafe { callback.OnNotify(std::ptr::null_mut()).unwrap() };
            group.observe(&mut baseline, [original; 2]);
            assert_eq!(group.status(), "notified");
            group.observe(&mut baseline, [Some(changed), original]);
            group.observe(&mut baseline, [original; 2]);
            assert_eq!(group.status(), "changed");
        }
    }

    #[test]
    fn other_outputs_keep_separate_baselines_and_latch_any_failed_read() {
        let low = Some(reading(true, 0.0));
        let high = Some(reading(false, 1.0));
        let mut balance = reading(false, 1.0);
        balance.channels[1] = f32::NAN;
        for invalid in [
            None,
            Some(balance),
            Some(reading(false, -0.1)),
            Some(reading(false, 1.1)),
            Some(reading(false, f32::NAN)),
            Some(reading(false, f32::INFINITY)),
        ] {
            let mut group = Group::default();
            let (mut first, mut second) = (None, None);
            group.observe(&mut first, [low; 2]);
            group.observe(&mut second, [high; 2]);
            assert_eq!(group.status(), "unchanged");
            group.observe(&mut second, [high, invalid]);
            group.observe(&mut first, [low; 2]);
            group.observe(&mut second, [high; 2]);
            assert_eq!(group.status(), "unknown");
        }
    }
}
