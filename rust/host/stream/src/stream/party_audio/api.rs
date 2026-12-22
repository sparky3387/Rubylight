//! Native API v1 state snapshots and validated mix writes for Couch Party Audio.

use super::{
    HubInner, MIRROR_OWNER_ONLY_MSG, Participant, PartyHub, SavedOwnerMix,
    control::{queue_broadcast, recompute_active},
    mirror::{MirrorAvailability, probe_mirror_availability, resolve_host_output_state},
};
use crate::{session_actions::Failure, state::Shared};
use butterpollo_media_policy::audio_dsp::party::PartyVoiceBus;
use butterpollo_session::{session_state::Refusal, state::Client};
use rubylight_native_api::{
    error::ErrorCode,
    party_audio::{
        DuckingLevel, HostOutputMode, HostOutputState, OwnMix, PartyAudioState as ApiState,
        PartyAudioWrite, SlotMix, reason as api_reason,
    },
};
use rubylight_protocol::party_audio::{
    DUCK_CLEAR_Q15, DUCK_OFF_Q15, DUCK_SUBTLE_Q15, UNITY_GAIN_Q15, gain_q15_to_pct, pan_pct_to_q15,
    pan_q15_to_pct, pct_to_gain_q15,
};
use std::sync::PoisonError;

impl PartyHub {
    /// Builds the Native API v1 `PartyAudioState` snapshot for `client`.
    pub fn api_state(&self, h: &Shared, client: &Client) -> ApiState {
        self.api_state_with_probe(h, client, || probe_mirror_availability(h))
    }

    pub(super) fn api_state_with_probe(
        &self,
        h: &Shared,
        client: &Client,
        probe_endpoint: impl FnOnce() -> MirrorAvailability,
    ) -> ApiState {
        self.sync_from_sessions(h);
        let snapshot = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(caller) = inner
                .participants
                .iter()
                .find(|p| p.client_uuid == client.uuid)
            else {
                return ApiState {
                    revision: inner.revision,
                    active: false,
                    reason: Some(api_reason::NO_SESSION.to_owned()),
                    caller_slot_id: 0,
                    caller_is_owner: false,
                    host_output: HostOutputState {
                        mode: inner.host_output_mode,
                        configurable: false,
                        endpoint_name: None,
                        reason: Some(api_reason::NO_SESSION.to_owned()),
                        message: None,
                    },
                    own_mix: OwnMix::default(),
                    slots: Vec::new(),
                };
            };
            snapshot_api_state(&inner, caller, &self.voice_bus, client)
        };
        // Probe WASAPI/disk endpoint availability strictly outside `self.inner`.
        finish_api_state(snapshot, probe_endpoint)
    }

    /// Applies a `POST /api/native/v1/audio/party` write from `client`.
    pub fn apply_api_write(
        &self,
        h: &Shared,
        client: &Client,
        write: &PartyAudioWrite,
    ) -> Result<ApiState, Failure> {
        self.apply_api_write_with_probe(h, client, write, || probe_mirror_availability(h))
    }

    pub(super) fn apply_api_write_with_probe(
        &self,
        h: &Shared,
        client: &Client,
        write: &PartyAudioWrite,
        probe_endpoint: impl FnOnce() -> MirrorAvailability,
    ) -> Result<ApiState, Failure> {
        self.sync_from_sessions(h);
        let caller_launch = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner
                .participants
                .iter()
                .find(|p| p.client_uuid == client.uuid)
                .map(|p| (p.launch_id.clone(), p.is_owner))
        };
        let Some((launch_id, is_owner)) = caller_launch else {
            return Err(Failure::from(Refusal::NoSession));
        };
        if let Some(own) = write.own_mix {
            if own.game_volume_pct.is_some_and(|v| v > 100) {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    "game_volume_pct must be between 0 and 100.",
                ));
            }
            if own.voice_volume_pct.is_some_and(|v| v > 200) {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    "voice_volume_pct must be between 0 and 200.",
                ));
            }
            if own.ducking == Some(DuckingLevel::Unknown) {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    "ducking must be off, subtle, or clear.",
                ));
            }
        }
        for slot in &write.slot_updates {
            if slot.volume_pct.is_some_and(|v| v > 200) {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    "slot volume_pct must be between 0 and 200.",
                ));
            }
            if slot.pan.is_some_and(|p| !(-100..=100).contains(&p)) {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    "slot pan must be between -100 and 100.",
                ));
            }
        }
        if let Some(mode) = write.host_output_mode {
            if mode == HostOutputMode::Unknown {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    "host_output_mode must be remote_only or couch_mirror.",
                ));
            }
            let can_change_host_output = is_owner || client.allows_host_control();
            if !can_change_host_output {
                return Err(Failure::new(
                    ErrorCode::NotSessionOwner,
                    MIRROR_OWNER_ONLY_MSG,
                ));
            }
        }

        if let Some(mode) = write.host_output_mode {
            self.set_host_output_mode(h, mode, None, None)?;
        }

        let snapshot = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let target_indices: Vec<(u32, usize)> = inner
                .participants
                .iter()
                .map(|p| (p.slot_id, p.bus_index))
                .collect();
            let Some(p) = inner
                .participants
                .iter_mut()
                .find(|p| p.launch_id == launch_id)
            else {
                return Err(Failure::from(Refusal::NoSession));
            };
            if let Some(own) = write.own_mix {
                let game_q15 = own
                    .game_volume_pct
                    .map_or_else(|| p.controls.game_gain_q15(), |v| pct_to_gain_q15(v, 100));
                let voice_q15 = own
                    .voice_volume_pct
                    .map_or_else(|| p.controls.voice_gain_q15(), |v| pct_to_gain_q15(v, 200));
                let (duck_depth_q15, ducking_enabled) = match own.ducking {
                    Some(level) => ducking_level_to_q15(level),
                    None => (p.controls.duck_depth_q15(), p.controls.ducking_enabled()),
                };
                let muted = own.muted.unwrap_or_else(|| p.controls.muted());
                p.controls
                    .set_own_mix(game_q15, voice_q15, duck_depth_q15, ducking_enabled, muted);
                let recall_key = (p.client_uuid.clone(), p.app_id);
                let is_owner_p = p.is_owner;
                if is_owner_p {
                    inner.owner_recall.insert(
                        recall_key,
                        SavedOwnerMix {
                            game_gain_q15: game_q15,
                            voice_gain_q15: voice_q15,
                            duck_depth_q15,
                            ducking_enabled,
                            muted,
                        },
                    );
                }
            }
            if !write.slot_updates.is_empty()
                && let Some(p) = inner.participants.iter().find(|p| p.launch_id == launch_id)
            {
                for update in &write.slot_updates {
                    if update.slot_id == p.slot_id {
                        continue; // Never override self-echo exclusion.
                    }
                    if let Some(&(_, bus_idx)) = target_indices
                        .iter()
                        .find(|(sid, _)| *sid == update.slot_id)
                    {
                        let cur = p.controls.slot(bus_idx);
                        let (cur_muted, cur_gain, cur_pan) = cur
                            .filter(|c| c.slot_id() == update.slot_id)
                            .map_or((false, UNITY_GAIN_Q15, 0), |c| {
                                (c.muted_for_me(), c.gain_q15(), c.pan_q15())
                            });
                        let muted = update.muted_for_me.unwrap_or(cur_muted);
                        let gain = update
                            .volume_pct
                            .map_or(cur_gain, |v| pct_to_gain_q15(v, 200));
                        let pan = update.pan.map_or(cur_pan, pan_pct_to_q15);
                        p.controls
                            .set_slot_override(bus_idx, update.slot_id, muted, gain, pan);
                    }
                }
            }
            inner.revision = inner.revision.wrapping_add(1);
            recompute_active(&mut inner);
            queue_broadcast(&mut inner, &self.voice_bus, &self.outgoing_pending);
            let caller = inner
                .participants
                .iter()
                .find(|p| p.launch_id == launch_id)
                .ok_or(Failure::from(Refusal::NoSession))?;
            snapshot_api_state(&inner, caller, &self.voice_bus, client)
        };
        // Probe WASAPI/disk endpoint availability strictly outside `self.inner`.
        Ok(finish_api_state(snapshot, probe_endpoint))
    }
}

fn ducking_level_to_q15(level: DuckingLevel) -> (u16, bool) {
    match level {
        DuckingLevel::Subtle => (DUCK_SUBTLE_Q15, true),
        DuckingLevel::Clear => (DUCK_CLEAR_Q15, true),
        DuckingLevel::Off | DuckingLevel::Unknown => (DUCK_OFF_Q15, false),
    }
}

fn q15_to_ducking_level(enabled: bool, depth_q15: u16) -> DuckingLevel {
    if !enabled || depth_q15 >= DUCK_OFF_Q15 {
        DuckingLevel::Off
    } else if depth_q15 <= 12_000 {
        DuckingLevel::Clear
    } else {
        DuckingLevel::Subtle
    }
}

struct ApiSnapshot {
    revision: u64,
    caller_slot_id: u32,
    caller_is_owner: bool,
    can_toggle_host: bool,
    host_output_mode: HostOutputMode,
    active_mirror_endpoint: Option<String>,
    mirror_fault: Option<String>,
    own_mix: OwnMix,
    slots: Vec<SlotMix>,
}

fn snapshot_api_state(
    inner: &HubInner,
    caller: &Participant,
    bus: &PartyVoiceBus,
    client: &Client,
) -> ApiSnapshot {
    let can_toggle_host = caller.is_owner || client.allows_host_control();
    let slots = inner
        .participants
        .iter()
        .map(|part| {
            let is_self = part.slot_id == caller.slot_id;
            let (mic_active, speaking) = bus
                .slot(part.bus_index)
                .map_or((false, false), |s| (s.mic_active(), s.speaking()));
            let (muted_for_me, gain_q15, pan_q15) = caller
                .controls
                .slot(part.bus_index)
                .filter(|c| c.slot_id() == part.slot_id)
                .map_or((false, UNITY_GAIN_Q15, 0), |c| {
                    (c.muted_for_me(), c.gain_q15(), c.pan_q15())
                });
            SlotMix {
                slot_id: part.slot_id,
                device_name: part.device_name.clone(),
                is_owner: part.is_owner,
                is_self,
                mic_active,
                speaking,
                muted_for_me: !is_self && muted_for_me,
                volume_pct: gain_q15_to_pct(gain_q15),
                pan: pan_q15_to_pct(pan_q15),
            }
        })
        .collect();
    ApiSnapshot {
        revision: inner.revision,
        caller_slot_id: caller.slot_id,
        caller_is_owner: caller.is_owner,
        can_toggle_host,
        host_output_mode: inner.host_output_mode,
        active_mirror_endpoint: inner
            .mirror
            .as_ref()
            .map(|mirror| mirror.endpoint_name().to_owned()),
        mirror_fault: inner.mirror_fault.clone(),
        own_mix: OwnMix {
            game_volume_pct: gain_q15_to_pct(caller.controls.game_gain_q15()),
            voice_volume_pct: gain_q15_to_pct(caller.controls.voice_gain_q15()),
            ducking: q15_to_ducking_level(
                caller.controls.ducking_enabled(),
                caller.controls.duck_depth_q15(),
            ),
            muted: caller.controls.muted(),
        },
        slots,
    }
}

fn finish_api_state(
    snapshot: ApiSnapshot,
    probe_endpoint: impl FnOnce() -> MirrorAvailability,
) -> ApiState {
    let availability = match snapshot.active_mirror_endpoint {
        Some(name) => MirrorAvailability::Available(name),
        None => probe_endpoint(),
    };
    let host_output = resolve_host_output_state(
        snapshot.host_output_mode,
        snapshot.can_toggle_host,
        availability,
        snapshot.mirror_fault.as_deref(),
    );
    ApiState {
        revision: snapshot.revision,
        active: true,
        reason: None,
        caller_slot_id: snapshot.caller_slot_id,
        caller_is_owner: snapshot.caller_is_owner,
        host_output,
        own_mix: snapshot.own_mix,
        slots: snapshot.slots,
    }
}
