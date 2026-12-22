//! Core Audio session notifications for the metadata-only console watch.
//! Callbacks only set a latch. The registering MTA thread owns all COM calls,
//! registrations and teardown, including on partial registration failure.

use super::super::console_audio::{AudioChange, SpeakerTrace};
use super::{
    AudioChanges, AudioStage, CoTaskWide, Snapshot, digest_label, endpoint_digest, endpoint_id,
};
use anyhow::{Result, ensure};
use butterpollo_win_io::audio_route::workstation::PlaybackCandidate;
use std::sync::{Arc, OnceLock};
use windows::{
    Win32::{
        Foundation::{S_FALSE, S_OK},
        Media::Audio::{
            AudioSessionDisconnectReason, AudioSessionState, AudioSessionStateActive,
            AudioSessionStateExpired, AudioSessionStateInactive, DEVICE_STATE_ACTIVE,
            IAudioSessionControl, IAudioSessionControl2, IAudioSessionEvents,
            IAudioSessionEvents_Impl, IAudioSessionManager2, IAudioSessionNotification,
            IAudioSessionNotification_Impl, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
            eRender,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    },
    core::{AgileReference, BOOL, GUID, HRESULT, Interface, PCWSTR, Ref, implement},
};

// AUDCLNT_SUCCESS(0x00d) per IAudioSessionControl2::GetProcessId.
// https://learn.microsoft.com/windows/win32/api/audiopolicy/nf-audiopolicy-iaudiosessioncontrol2-getprocessid
const AUDCLNT_S_NO_SINGLE_PROCESS: HRESULT = HRESULT(0x0889_000d);

// Retain the session passed to OnSessionCreated until the registering MTA
// has finished. Without a reference a short setup session can disappear
// between enumerations. No session methods are called from this callback.
type Retained =
    [OnceLock<AgileReference<IAudioSessionControl>>; super::super::MAX_SPEAKER_SESSIONS as usize];

#[implement(IAudioSessionNotification, IAudioSessionEvents)]
struct Listener {
    changed: Arc<AudioChanges>,
    activation: AudioChange,
    speaker: Option<Arc<Retained>>,
}

impl IAudioSessionNotification_Impl for Listener_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        if let Some(retained) = &self.speaker {
            if let Some(index) = self.changed.speaker_created()
                && session
                    .as_ref()
                    .and_then(|s| AgileReference::new(s).ok())
                    .is_none_or(|reference| retained[index].set(reference).is_err())
            {
                self.changed.record(AudioChanges::REFERENCE_FAILED);
            }
        } else {
            self.changed.record(AudioChanges::CREATED);
        }
        Ok(())
    }
}

impl IAudioSessionEvents_Impl for Listener_Impl {
    fn OnStateChanged(&self, state: AudioSessionState) -> windows::core::Result<()> {
        self.changed.session_state(
            self.activation,
            if state == AudioSessionStateActive {
                self.activation
            } else if state == AudioSessionStateInactive {
                AudioChanges::INACTIVE
            } else if state == AudioSessionStateExpired {
                AudioChanges::EXPIRED
            } else {
                AudioChanges::STATE
            },
        );
        Ok(())
    }
    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> windows::core::Result<()> {
        self.changed.record(AudioChanges::DISCONNECTED);
        Ok(())
    }
    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> windows::core::Result<()> {
        self.changed.record(AudioChanges::GROUPING);
        Ok(())
    }

    // Names, icons, and mixer controls provide no attribution. Do not read them.
    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnChannelVolumeChanged(
        &self,
        _: u32,
        _: *const f32,
        _: u32,
        _: *const GUID,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

pub(super) struct Subscriptions {
    retained: Arc<Retained>,
    processed: usize,
    pub pin: Option<PlaybackCandidate>,
    pub trace: Option<SpeakerTrace>,
    changed: Arc<AudioChanges>,
    managers: Vec<(IAudioSessionManager2, IAudioSessionNotification)>,
    controls: Vec<(IAudioSessionControl2, IAudioSessionEvents)>,
}

impl Subscriptions {
    pub fn new(changed: Arc<AudioChanges>, pin: Option<PlaybackCandidate>) -> Self {
        Self {
            retained: Arc::default(),
            processed: 0,
            pin,
            trace: None,
            changed,
            managers: Vec::new(),
            controls: Vec::new(),
        }
    }

    pub fn attribute_created(&mut self, baseline: &Snapshot) -> Result<()> {
        let Some(trace) = &mut self.trace else {
            return Ok(());
        };
        while let Some(reference) = self.retained.get(self.processed).and_then(OnceLock::get) {
            let control: IAudioSessionControl2 = reference
                .resolve()
                .and_then(|session| session.cast())
                .map_err(|_| AudioStage("speaker_reference"))?;
            // SAFETY: the retained interface was resolved on this MTA.
            let system = unsafe { control.IsSystemSoundsSession() };
            ensure!(system == S_FALSE, AudioStage("unexpected_shared_output"));
            let mut observed = Snapshot::default();
            inspect(&mut observed, trace.endpoint(), &control, false)?;
            trace.created(baseline, observed)?;
            self.processed += 1;
        }
        Ok(())
    }

    fn listener(&self, render: bool, system: bool, speaker: bool) -> Listener {
        Listener {
            changed: self.changed.clone(),
            activation: if speaker && system {
                AudioChanges::SPEAKER_SYSTEM_ACTIVE
            } else {
                AudioChanges::activation(render, system)
            },
            speaker: speaker.then(|| self.retained.clone()),
        }
    }

    pub fn close(&mut self) -> Result<()> {
        let mut ok = true;
        // SAFETY: Only successful registrations are in these lists. Drain
        // every one with its original listener before releasing the listener.
        unsafe {
            for (control, events) in self.controls.drain(..) {
                ok &= control.UnregisterAudioSessionNotification(&events).is_ok();
            }
            for (manager, created) in self.managers.drain(..) {
                ok &= manager.UnregisterSessionNotification(&created).is_ok();
            }
        }
        ensure!(ok, AudioStage("session_unsubscribe"));
        Ok(())
    }
}

impl Drop for Subscriptions {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Register before taking the baseline. Subsequent inventories use fresh
/// enumerators without replacing any of the original subscriptions.
pub(super) fn observe(mut subscribe: Option<&mut Subscriptions>) -> Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    // SAFETY: The caller owns an initialized MTA for the full watch. Each
    // retained interface is cloned on this apartment and holds a COM reference.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|_| AudioStage("enumerator"))?;
        for flow in [eRender, eCapture] {
            let devices = enumerator
                .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
                .map_err(|_| AudioStage("endpoints"))?;
            let count = devices.GetCount().map_err(|_| AudioStage("device_count"))?;
            ensure!(count <= 256, AudioStage("device_limit"));
            for index in 0..count {
                let device = devices.Item(index).map_err(|_| AudioStage("device"))?;
                let raw = endpoint_id(&device).ok_or(AudioStage("device_identity"))?;
                let id = endpoint_digest(&raw);
                let speaker = flow == eRender
                    && subscribe
                        .as_ref()
                        .and_then(|watch| watch.pin.as_ref())
                        .is_some_and(|pin| pin.matches_endpoint(&raw));
                snapshot.device(flow == eRender, &id)?;
                let manager: IAudioSessionManager2 = device
                    .Activate(CLSCTX_ALL, None)
                    .map_err(|_| AudioStage("manager"))?;
                if let Some(watch) = subscribe.as_deref_mut() {
                    if speaker {
                        ensure!(watch.trace.is_none(), AudioStage("duplicate_device"));
                        watch.trace = Some(SpeakerTrace::new(id.clone()));
                    }
                    let created: IAudioSessionNotification =
                        watch.listener(flow == eRender, false, speaker).into();
                    manager
                        .RegisterSessionNotification(&created)
                        .map_err(|_| AudioStage("session_creation_watch"))?;
                    watch.managers.push((manager.clone(), created));
                }
                // GetCount arms new-session notifications, including when
                // the endpoint currently has no sessions.
                let sessions = manager
                    .GetSessionEnumerator()
                    .map_err(|_| AudioStage("sessions"))?;
                let count = sessions
                    .GetCount()
                    .map_err(|_| AudioStage("session_count"))?;
                ensure!((0..=4096).contains(&count), AudioStage("session_limit"));
                for session in 0..count {
                    let control: IAudioSessionControl2 = sessions
                        .GetSession(session)
                        .map_err(|_| AudioStage("session"))?
                        .cast()
                        .map_err(|_| AudioStage("control"))?;
                    // Classify only the session type and endpoint direction.
                    // Subscribe before reading process or activity state.
                    let system_sound = match control.IsSystemSoundsSession() {
                        S_OK => true,
                        S_FALSE => false,
                        _ => return Err(AudioStage("system_sounds_query").into()),
                    };
                    if let Some(watch) = subscribe.as_deref_mut() {
                        let events: IAudioSessionEvents = watch
                            .listener(flow == eRender, system_sound, speaker)
                            .into();
                        control
                            .RegisterAudioSessionNotification(&events)
                            .map_err(|_| AudioStage("session_state_watch"))?;
                        watch.controls.push((control.clone(), events));
                    }
                    inspect(&mut snapshot, &id, &control, system_sound)?;
                }
            }
        }
    }
    Ok(snapshot)
}

fn inspect(
    snapshot: &mut Snapshot,
    endpoint: &str,
    control: &IAudioSessionControl2,
    system_sound: bool,
) -> Result<()> {
    // SAFETY: The out pointer lives through the synchronous call. The normal
    // wrapper loses the successful AUDCLNT_S_NO_SINGLE_PROCESS status.
    unsafe {
        let mut pid = 0;
        let status =
            (Interface::vtable(control).GetProcessId)(Interface::as_raw(control), &mut pid);
        let shared = match status {
            S_OK => false,
            AUDCLNT_S_NO_SINGLE_PROCESS => true,
            _ => return Err(AudioStage("process_query").into()),
        };
        let state = control
            .GetState()
            .map_err(|_| AudioStage("session_state"))?;
        ensure!(
            state == AudioSessionStateActive || state == AudioSessionStateInactive,
            AudioStage("session_expired")
        );
        let active = state == AudioSessionStateActive;
        let instance = CoTaskWide::new(
            control
                .GetSessionInstanceIdentifier()
                .map_err(|_| AudioStage("session_identity"))?,
        );
        let id = instance
            .identifier()
            .ok_or(AudioStage("session_identity"))?;
        snapshot.session(
            endpoint,
            digest_label(id.as_bytes()),
            pid,
            shared,
            active,
            system_sound,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::DisconnectReasonDeviceRemoval;

    #[test]
    fn in_memory_callbacks_fence_the_whole_inventory_without_a_device() {
        for (event, expected) in [
            "notification_session_created",
            "notification_system_render_active",
            "notification_session_disconnected",
            "notification_session_grouping",
            "notification_session_expired",
            "notification_session_state",
        ]
        .into_iter()
        .enumerate()
        {
            let changed = Arc::new(AudioChanges::default());
            let subscriptions = Subscriptions::new(changed.clone(), None);
            let events: IAudioSessionEvents = subscriptions.listener(true, true, false).into();
            let created: IAudioSessionNotification = events.cast().unwrap();
            changed.check().unwrap();
            // SAFETY: These objects implement our own handlers. The creation
            // handler ignores its parameter, including a null test reference.
            // Both GUID references remain valid for the duration of the call.
            unsafe {
                match event {
                    0 => created.OnSessionCreated(None).unwrap(),
                    4 => events.OnStateChanged(AudioSessionStateExpired).unwrap(),
                    5 => events.OnStateChanged(AudioSessionState(-1)).unwrap(),
                    1 => {
                        events.OnStateChanged(AudioSessionStateActive).unwrap();
                        events.OnStateChanged(AudioSessionStateInactive).unwrap();
                    }
                    2 => events
                        .OnSessionDisconnected(DisconnectReasonDeviceRemoval)
                        .unwrap(),
                    _ => events
                        .OnGroupingParamChanged(&GUID::zeroed(), &GUID::zeroed())
                        .unwrap(),
                }
            }
            drop(subscriptions);
            assert_eq!(changed.check().unwrap_err().to_string(), expected);
            assert!(
                Snapshot::default()
                    .recheck(&changed, || panic!("watch retired"))
                    .is_err()
            );
        }
    }
}
