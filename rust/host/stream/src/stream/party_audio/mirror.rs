//! Host PC couch-speaker mirror lifecycle, fault handling, and WASAPI endpoint probing.

use super::{
    MIRROR_ALREADY_ON_SPEAKERS_MSG, MIRROR_OWNER_ONLY_MSG, MIRROR_UNAVAILABLE_MSG, MirrorTap,
    PartyHub, WARNING_MIRROR,
    control::{queue_broadcast, recompute_active},
};
use crate::{
    session_actions::Failure,
    state::{Session, Shared},
};
use butterpollo_session::session_state::Refusal;
use butterpollo_win_io::audio_party_route::{self, CouchMirror, MirrorEndpoint};
use rubylight_native_api::{
    error::ErrorCode,
    party_audio::{HostOutputMode, HostOutputState, reason as api_reason},
};
use std::sync::{Arc, PoisonError, Weak, atomic::Ordering};

pub(super) enum MirrorAvailability {
    Available(String),
    AlreadyPlayingOnHost(String),
    Unavailable,
}

fn mirror_availability_from_endpoint(endpoint: MirrorEndpoint) -> MirrorAvailability {
    match endpoint {
        MirrorEndpoint::Available(ep) => MirrorAvailability::Available(ep.name),
        MirrorEndpoint::AlreadyPlayingOnHost(ep) => {
            MirrorAvailability::AlreadyPlayingOnHost(ep.name)
        }
        MirrorEndpoint::Unavailable => MirrorAvailability::Unavailable,
    }
}

pub(super) fn resolve_host_output_state(
    mode: HostOutputMode,
    can_toggle_host: bool,
    availability: MirrorAvailability,
    mirror_fault: Option<&str>,
) -> HostOutputState {
    let endpoint_name = match &availability {
        MirrorAvailability::Available(name) | MirrorAvailability::AlreadyPlayingOnHost(name) => {
            Some(name.clone())
        }
        MirrorAvailability::Unavailable => None,
    };
    let (configurable, reason, message) = if !can_toggle_host {
        (
            false,
            Some(api_reason::NOT_SESSION_OWNER.to_owned()),
            Some(MIRROR_OWNER_ONLY_MSG.to_owned()),
        )
    } else if matches!(availability, MirrorAvailability::AlreadyPlayingOnHost(_)) {
        (
            false,
            Some(api_reason::DISABLED.to_owned()),
            Some(MIRROR_ALREADY_ON_SPEAKERS_MSG.to_owned()),
        )
    } else if let Some(fault) = mirror_fault {
        (
            matches!(availability, MirrorAvailability::Available(_)),
            Some(api_reason::ENDPOINT_UNAVAILABLE.to_owned()),
            Some(fault.to_owned()),
        )
    } else if matches!(availability, MirrorAvailability::Unavailable) {
        (
            false,
            Some(api_reason::ENDPOINT_UNAVAILABLE.to_owned()),
            Some(MIRROR_UNAVAILABLE_MSG.to_owned()),
        )
    } else {
        (true, None, None)
    };
    HostOutputState {
        mode,
        configurable,
        endpoint_name,
        reason,
        message,
    }
}

pub(super) fn probe_mirror_availability(h: &Shared) -> MirrorAvailability {
    #[cfg(any(test, feature = "test-support"))]
    if h.reconnect_fixture().is_some() {
        return MirrorAvailability::Available("Speakers (Test Fixture)".to_owned());
    }
    mirror_availability_from_endpoint(audio_party_route::mirror_endpoint(&h.directory))
}

impl PartyHub {
    fn host_output_cancelled(
        &self,
        h: &Shared,
        mode: HostOutputMode,
        expected_epoch: Option<u64>,
        session: Option<&Weak<Session>>,
    ) -> bool {
        if let Some(expected) = expected_epoch
            && self.teardown_epoch.load(Ordering::Acquire) != expected
        {
            return true;
        }
        if h.stop.load(Ordering::Acquire) {
            return true;
        }
        mode == HostOutputMode::CouchMirror
            && session.is_some_and(|weak| weak.upgrade().is_none_or(|s| s.stopping()))
    }

    pub(super) fn set_host_output_mode(
        &self,
        h: &Shared,
        mode: HostOutputMode,
        expected_epoch: Option<u64>,
        session: Option<&Weak<Session>>,
    ) -> Result<(), Failure> {
        // Serialize all mirror start/stop/recover transitions so any prior mirror is stopped and
        // recovered before a new one snapshots speaker mute/volume and writes its recovery journal.
        let _lifecycle = self
            .mirror_lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.host_output_cancelled(h, mode, expected_epoch, session) {
            return Err(Failure::from(Refusal::NoSession));
        }
        let existing_mode = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .host_output_mode;
        if existing_mode == mode {
            return Ok(());
        }
        match mode {
            HostOutputMode::RemoteOnly => {
                let dropped = {
                    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    inner.host_output_mode = HostOutputMode::RemoteOnly;
                    inner.mirror_fault = None;
                    inner.mirror_generation = inner.mirror_generation.wrapping_add(1);
                    self.mirror_active.store(false, Ordering::Release);
                    *self
                        .mirror_ring
                        .write()
                        .unwrap_or_else(PoisonError::into_inner) = None;
                    inner.revision = inner.revision.wrapping_add(1);
                    recompute_active(&mut inner);
                    inner.mirror.take()
                };
                drop(dropped);
                #[cfg(any(test, feature = "test-support"))]
                let skip_recover = self.logical_mirror_only_for_test();
                #[cfg(not(any(test, feature = "test-support")))]
                let skip_recover = false;
                if !skip_recover {
                    let _ = audio_party_route::recover(&h.directory);
                }
                h.warnings.clear(WARNING_MIRROR);
                Ok(())
            }
            HostOutputMode::CouchMirror => {
                #[cfg(any(test, feature = "test-support"))]
                if h.reconnect_fixture().is_some() || self.logical_mirror_only_for_test() {
                    // GPU-free test harness: toggle logical state without opening real WASAPI.
                    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    if inner.participants.is_empty()
                        || self.host_output_cancelled(h, mode, expected_epoch, session)
                    {
                        return Err(Failure::from(Refusal::NoSession));
                    }
                    inner.host_output_mode = HostOutputMode::CouchMirror;
                    inner.mirror_fault = None;
                    inner.revision = inner.revision.wrapping_add(1);
                    recompute_active(&mut inner);
                    return Ok(());
                }
                if self
                    .inner
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .participants
                    .is_empty()
                {
                    return Err(Failure::from(Refusal::NoSession));
                }
                if matches!(
                    audio_party_route::mirror_endpoint(&h.directory),
                    MirrorEndpoint::AlreadyPlayingOnHost(_)
                ) {
                    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    inner.host_output_mode = HostOutputMode::RemoteOnly;
                    inner.mirror_fault = None;
                    recompute_active(&mut inner);
                    return Err(Failure::new(
                        ErrorCode::TemporarilyUnavailable,
                        MIRROR_ALREADY_ON_SPEAKERS_MSG,
                    ));
                }
                // Stop and recover any lingering prior mirror BEFORE starting a new one so
                // `was_muted_before` and `party-audio-recovery.json` cannot be clobbered.
                let (prior_mirror, generation) = {
                    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    self.mirror_active.store(false, Ordering::Release);
                    *self
                        .mirror_ring
                        .write()
                        .unwrap_or_else(PoisonError::into_inner) = None;
                    inner.mirror_generation = inner.mirror_generation.wrapping_add(1);
                    (inner.mirror.take(), inner.mirror_generation)
                };
                if let Some(old) = prior_mirror {
                    drop(old);
                    let _ = audio_party_route::recover(&h.directory);
                }
                if self.host_output_cancelled(h, mode, expected_epoch, session) {
                    return Err(Failure::from(Refusal::NoSession));
                }
                let weak_host = Arc::downgrade(h);
                let on_fault: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |reason| {
                    if let Some(host) = weak_host.upgrade() {
                        host.party_audio.on_mirror_fault(&host, generation, reason);
                    }
                });
                match CouchMirror::start(&h.directory, Some(on_fault)) {
                    Ok(mirror) => {
                        let ring = mirror.ring().clone();
                        enum InstallOutcome {
                            Installed(Option<CouchMirror>),
                            Cancelled(CouchMirror),
                            Faulted(CouchMirror, String),
                        }
                        let outcome = {
                            let mut inner =
                                self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                            if inner.participants.is_empty()
                                || self.host_output_cancelled(h, mode, expected_epoch, session)
                            {
                                InstallOutcome::Cancelled(mirror)
                            } else if inner.mirror_generation != generation
                                || mirror.fault_reason().is_some()
                            {
                                if inner.mirror_generation == generation {
                                    inner.mirror_generation =
                                        inner.mirror_generation.wrapping_add(1);
                                }
                                let reason = inner
                                    .mirror_fault
                                    .clone()
                                    .or_else(|| mirror.fault_reason())
                                    .unwrap_or_else(|| MIRROR_UNAVAILABLE_MSG.to_owned());
                                self.mirror_active.store(false, Ordering::Release);
                                *self
                                    .mirror_ring
                                    .write()
                                    .unwrap_or_else(PoisonError::into_inner) = None;
                                inner.host_output_mode = HostOutputMode::RemoteOnly;
                                inner.mirror_fault = Some(reason.clone());
                                recompute_active(&mut inner);
                                InstallOutcome::Faulted(mirror, reason)
                            } else {
                                inner.host_output_mode = HostOutputMode::CouchMirror;
                                inner.mirror_fault = None;
                                *self
                                    .mirror_ring
                                    .write()
                                    .unwrap_or_else(PoisonError::into_inner) = Some(MirrorTap {
                                    owner_launch_id: inner.owner_launch_id.clone(),
                                    ring,
                                });
                                self.mirror_active.store(true, Ordering::Release);
                                inner.revision = inner.revision.wrapping_add(1);
                                recompute_active(&mut inner);
                                InstallOutcome::Installed(inner.mirror.replace(mirror))
                            }
                        };
                        match outcome {
                            InstallOutcome::Installed(previous) => {
                                drop(previous);
                                h.warnings.clear(WARNING_MIRROR);
                                Ok(())
                            }
                            InstallOutcome::Cancelled(stale) => {
                                drop(stale);
                                let _ = audio_party_route::recover(&h.directory);
                                Err(Failure::from(Refusal::NoSession))
                            }
                            InstallOutcome::Faulted(stale, reason) => {
                                drop(stale);
                                let _ = audio_party_route::recover(&h.directory);
                                h.warnings.set(WARNING_MIRROR, &reason);
                                Err(Failure::new(ErrorCode::TemporarilyUnavailable, reason))
                            }
                        }
                    }
                    Err(error) => {
                        if self.host_output_cancelled(h, mode, expected_epoch, session) {
                            return Err(Failure::from(Refusal::NoSession));
                        }
                        tracing::warn!(%error, "party audio: couch mirror could not start");
                        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                        inner.host_output_mode = HostOutputMode::RemoteOnly;
                        inner.mirror_fault = Some(MIRROR_UNAVAILABLE_MSG.to_owned());
                        recompute_active(&mut inner);
                        h.warnings.set(WARNING_MIRROR, MIRROR_UNAVAILABLE_MSG);
                        Err(Failure::new(
                            ErrorCode::TemporarilyUnavailable,
                            MIRROR_UNAVAILABLE_MSG,
                        ))
                    }
                }
            }
            HostOutputMode::Unknown => Err(Failure::new(
                ErrorCode::InvalidRequest,
                "Unknown host_output_mode.",
            )),
        }
    }

    pub(super) fn on_mirror_fault(&self, h: &Shared, generation: u64, reason: String) {
        // Invoked on the mirror render thread after it has already stopped WASAPI and run
        // `audio_party_route::recover`. Must NOT lock `mirror_lifecycle` (which a stopper may hold
        // while joining the mirror thread); instead gate on `mirror_generation` under `inner`.
        let dropped = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.mirror_generation != generation {
                return;
            }
            inner.mirror_generation = inner.mirror_generation.wrapping_add(1);
            self.mirror_active.store(false, Ordering::Release);
            *self
                .mirror_ring
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
            inner.host_output_mode = HostOutputMode::RemoteOnly;
            inner.mirror_fault = Some(reason.clone());
            inner.revision = inner.revision.wrapping_add(1);
            recompute_active(&mut inner);
            queue_broadcast(&mut inner, &self.voice_bus, &self.outgoing_pending);
            inner.mirror.take()
        };
        drop(dropped);
        h.warnings.set(WARNING_MIRROR, &reason);
    }
}
