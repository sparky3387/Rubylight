//! Track the actual controls on the console's dedicated virtual speaker.
//! A driver's default-volume property is distinct from a live control change.

use super::{PinRefusal, policy};
use anyhow::{Result, ensure};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use windows::{
    Win32::{
        Media::Audio::{
            AUDIO_VOLUME_NOTIFICATION_DATA,
            Endpoints::{
                IAudioEndpointVolume, IAudioEndpointVolumeCallback,
                IAudioEndpointVolumeCallback_Impl,
            },
        },
        System::Com::CLSCTX_ALL,
    },
    core::{PCWSTR, implement},
};

#[implement(IAudioEndpointVolumeCallback)]
struct Listener(Arc<AtomicU64>);

impl IAudioEndpointVolumeCallback_Impl for Listener_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        // A brief change followed by a restore must still retire every
        // speaker binding. Never issue a COM query on a callback thread.
        self.0.store(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(PartialEq)]
struct Levels {
    muted: bool,
    master: f32,
    channels: Vec<f32>,
}

impl Levels {
    fn read(volume: &IAudioEndpointVolume) -> Result<Self> {
        // SAFETY: The endpoint is retained by this apartment for the full
        // watch. Only read supported channels and bound all driver counts.
        unsafe {
            let count = volume.GetChannelCount()?;
            ensure!((1..=32).contains(&count), PinRefusal::Watch);
            let mut channels = Vec::with_capacity(count as usize);
            for index in 0..count {
                channels.push(volume.GetChannelVolumeLevelScalar(index)?);
            }
            let master = volume.GetMasterVolumeLevelScalar()?;
            ensure!(
                channels
                    .iter()
                    .chain([&master])
                    .all(|v| (0.0..=1.0).contains(v)),
                PinRefusal::Watch
            );
            Ok(Self {
                muted: volume.GetMute()?.as_bool(),
                master,
                channels,
            })
        }
    }
}

struct Registration {
    volume: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
    events: Arc<AtomicU64>,
}

pub(super) struct Watch {
    registered: Registration,
    baseline: Levels,
}

impl Watch {
    pub(super) fn start(id: &str, events: Arc<AtomicU64>) -> Result<Self> {
        let wide = crate::text::to_wide(id);
        // SAFETY: The topology watch owns COM. The ID is the original
        // enumerated endpoint and the wide string outlives GetDevice.
        let volume: IAudioEndpointVolume = unsafe {
            let device = policy::enumerator()?.GetDevice(PCWSTR(wide.as_ptr()))?;
            ensure!(
                policy::device_id(&device)?.eq_ignore_ascii_case(id),
                PinRefusal::Watch
            );
            device.Activate(CLSCTX_ALL, None)?
        };
        let callback: IAudioEndpointVolumeCallback = Listener(events.clone()).into();
        // SAFETY: Both references stay live until unregistered in Drop.
        unsafe { volume.RegisterControlChangeNotify(&callback)? };
        // Arm the latch before reading any control. Even if the first
        // sample fails, the registration must be removed on this apartment.
        let registered = Registration {
            volume,
            callback,
            events,
        };
        let baseline = Levels::read(&registered.volume)?;
        let watch = Self {
            registered,
            baseline,
        };
        watch.recheck()?;
        Ok(watch)
    }

    pub(super) fn recheck(&self) -> Result<()> {
        ensure!(
            Levels::read(&self.registered.volume)? == self.baseline
                && self.registered.events.load(Ordering::SeqCst) == 0,
            PinRefusal::Notification
        );
        Ok(())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: The owner drops us before its COM guard, on this apartment.
        let _ = unsafe { self.volume.UnregisterControlChangeNotify(&self.callback) };
    }
}
