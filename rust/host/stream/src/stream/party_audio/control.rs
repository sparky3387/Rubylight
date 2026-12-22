//! `0x554C` wire control dispatch, ENet StateSync delivery, and per-peer outgoing queues.

use super::{HubInner, Participant, PartyHub, PeerPartyAudio, SavedOwnerMix, worker::ControlTask};
use crate::{
    state::{Session, Shared},
    stream::control::{ControlPeer, ControlSocket},
};
use butterpollo_media_policy::audio_dsp::party::PartyVoiceBus;
use butterpollo_session::{session::Role, state::Client};
use rubylight_native_api::party_audio::HostOutputMode;
use rubylight_protocol::party_audio::{
    DUCK_OFF_Q15, MAX_GAME_GAIN_Q15, MAX_PAN_Q15, MIN_DUCK_Q15, MIN_PAN_Q15, Opcode,
    PARTY_AUDIO_CONTROL_MESSAGE_TYPE, PartyAudioCommand, PartyAudioMessage,
    PartyAudioState as WireState, SlotSummary, UNITY_GAIN_Q15, flags as wire_flags, slot_flags,
};
use rusty_enet::{Host, Packet, PacketKind, PeerID};
use std::{
    net::UdpSocket,
    sync::{
        Arc, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

impl PartyHub {
    pub(super) fn take_outgoing_for_peer(
        &self,
        control_wake: &Arc<UdpSocket>,
        peer_state: &mut PeerPartyAudio,
        s: &Arc<Session>,
    ) -> Vec<Vec<u8>> {
        match *peer_state {
            PeerPartyAudio::Ignored => return Vec::new(),
            PeerPartyAudio::Active if !self.has_outgoing() => return Vec::new(),
            PeerPartyAudio::NeedsWake | PeerPartyAudio::Active => {}
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let maybe_idx = inner
            .participants
            .iter()
            .position(|part| part.launch_id == s.launch.id);
        let idx = match maybe_idx {
            Some(idx) => idx,
            None if *peer_state == PeerPartyAudio::NeedsWake
                && s.launch.role == Role::Stream
                && !s.stopping() =>
            {
                drop(inner);
                let (slot_id, _) = self.register_stream(s);
                if slot_id == 0 {
                    *peer_state = PeerPartyAudio::Ignored;
                    return Vec::new();
                }
                inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                match inner
                    .participants
                    .iter()
                    .position(|part| part.launch_id == s.launch.id)
                {
                    Some(idx) => idx,
                    None => {
                        refresh_outgoing_pending(&inner, &self.outgoing_pending);
                        return Vec::new();
                    }
                }
            }
            None => {
                refresh_outgoing_pending(&inner, &self.outgoing_pending);
                return Vec::new();
            }
        };
        let part = &mut inner.participants[idx];
        if !part.opted_in {
            *peer_state = PeerPartyAudio::Ignored;
            return Vec::new();
        }
        if part.wake.is_none() {
            part.wake = Some(control_wake.clone());
        }
        *peer_state = PeerPartyAudio::Active;
        let frames = if part.outgoing.is_empty() {
            Vec::new()
        } else {
            part.outgoing.drain(..).collect()
        };
        refresh_outgoing_pending(&inner, &self.outgoing_pending);
        frames
    }
}

/// The launch opt-in gate for an incoming `0x554C` command: DESCRIBE offers
/// `0x554C` only to a `Role::Stream` launch that asked with `rlPartyAudio=1`
/// (`crate::extensions::party_audio_stream`, the same test
/// [`PeerPartyAudio::from_launch`] caches), so a peer whose launch never opted
/// in is ignored here too, however it speaks. `None` for such a peer and for a
/// payload that is not a valid command.
pub(super) fn accepted_command(s: &Session, payload: &[u8]) -> Option<PartyAudioCommand> {
    if PeerPartyAudio::from_launch(&s.launch) == PeerPartyAudio::Ignored {
        tracing::debug!(
            client = %s.launch.client.name,
            "ignoring 0x554C party audio from a peer that did not opt in at launch"
        );
        return None;
    }
    match PartyAudioMessage::decode(payload) {
        Some(PartyAudioMessage::Command(cmd)) => Some(cmd),
        _ => {
            tracing::debug!(len = payload.len(), "invalid 0x554C party audio command");
            None
        }
    }
}

/// Called from `stream/control/extensions.rs` on incoming `0x554C` frames.
pub(in crate::stream) fn handle_control(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    payload: &[u8],
    encrypted: bool,
) {
    if !encrypted {
        tracing::debug!("ignoring unencrypted 0x554C party audio packet");
        return;
    }
    if s.launch.role != Role::Stream {
        return;
    }
    let Some(cmd) = accepted_command(s, payload) else {
        return;
    };
    let (slot_id, _) = h.party_audio.register_stream(s);
    match cmd.opcode {
        Opcode::SetOwnMix => {
            if slot_id != 0 {
                p.party_audio = PeerPartyAudio::Active;
            }
            apply_wire_own_mix(&h.party_audio, control_wake, s, &cmd);
        }
        Opcode::SetGuestSlot => {
            if slot_id != 0 {
                p.party_audio = PeerPartyAudio::Active;
            }
            apply_wire_guest_slot(&h.party_audio, control_wake, s, &cmd);
        }
        Opcode::SetHostOutput => {
            if slot_id != 0 {
                p.party_audio = PeerPartyAudio::Active;
            }
            apply_wire_host_output(h, control_wake, s, &cmd);
        }
        Opcode::StateSync => {}
    }
}

/// Called from `stream/control/extensions.rs` in `send_extension_updates` to flush queued `0x554C`
/// `StateSync` packets for opted-in peers. Stock clients never receive `0x554C`.
pub(in crate::stream) fn send_outgoing(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Arc<Session>,
) {
    let frames = h
        .party_audio
        .take_outgoing_for_peer(control_wake, &mut p.party_audio, s);
    for frame in frames {
        match p.encrypt(s, PARTY_AUDIO_CONTROL_MESSAGE_TYPE, &frame) {
            Ok(message) => {
                if let Err(error) = host
                    .peer_mut(peer_id)
                    .send(0, &Packet::new(message, PacketKind::Reliable))
                {
                    tracing::debug!(%error, "party audio StateSync not sent");
                }
            }
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "party audio StateSync not encrypted");
            }
        }
    }
}

pub(super) fn apply_wire_own_mix(
    hub: &PartyHub,
    control_wake: &Arc<UdpSocket>,
    s: &Arc<Session>,
    cmd: &PartyAudioCommand,
) {
    let mut inner = hub.inner.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(p) = inner
        .participants
        .iter_mut()
        .find(|p| p.launch_id == s.launch.id)
    else {
        return;
    };
    p.opted_in = true;
    p.wake = Some(control_wake.clone());
    let game_q15 = cmd.game_gain_q15.min(MAX_GAME_GAIN_Q15);
    let voice_q15 = cmd.voice_gain_q15;
    let ducking_enabled = cmd.flags & wire_flags::DUCKING_ENABLED != 0;
    let duck_depth_q15 = if ducking_enabled {
        cmd.duck_depth_q15.clamp(MIN_DUCK_Q15, DUCK_OFF_Q15)
    } else {
        DUCK_OFF_Q15
    };
    let muted = cmd.flags & wire_flags::MUTED != 0;
    p.controls
        .set_own_mix(game_q15, voice_q15, duck_depth_q15, ducking_enabled, muted);
    let is_owner = p.is_owner;
    let recall_key = (p.client_uuid.clone(), p.app_id);
    if is_owner {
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
    inner.revision = inner.revision.wrapping_add(1);
    recompute_active(&mut inner);
    queue_state_for_launch(
        &mut inner,
        &hub.voice_bus,
        &hub.outgoing_pending,
        &s.launch.id,
    );
}

fn apply_wire_guest_slot(
    hub: &PartyHub,
    control_wake: &Arc<UdpSocket>,
    s: &Arc<Session>,
    cmd: &PartyAudioCommand,
) {
    let mut inner = hub.inner.lock().unwrap_or_else(PoisonError::into_inner);
    let target_bus = inner
        .participants
        .iter()
        .find(|p| p.slot_id == cmd.target_slot_id)
        .map(|p| p.bus_index);
    let Some(p) = inner
        .participants
        .iter_mut()
        .find(|p| p.launch_id == s.launch.id)
    else {
        return;
    };
    p.opted_in = true;
    p.wake = Some(control_wake.clone());
    if cmd.target_slot_id != 0
        && cmd.target_slot_id != p.slot_id
        && let Some(bus_index) = target_bus
    {
        let muted_for_me = cmd.flags & wire_flags::MUTED != 0;
        let pan_q15 = cmd.target_pan_q15.clamp(MIN_PAN_Q15, MAX_PAN_Q15);
        p.controls.set_slot_override(
            bus_index,
            cmd.target_slot_id,
            muted_for_me,
            cmd.voice_gain_q15,
            pan_q15,
        );
        inner.revision = inner.revision.wrapping_add(1);
        recompute_active(&mut inner);
    }
    queue_state_for_launch(
        &mut inner,
        &hub.voice_bus,
        &hub.outgoing_pending,
        &s.launch.id,
    );
}

pub(super) fn apply_wire_host_output(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    s: &Arc<Session>,
    cmd: &PartyAudioCommand,
) {
    let hub = &h.party_audio;
    let is_owner = s.launch.guest().is_none();
    let host_control = h
        .paired
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clients
        .iter()
        .find(|c| c.uuid == s.launch.client.uuid)
        .is_some_and(Client::allows_host_control);
    let allowed = is_owner || host_control;
    {
        let mut inner = hub.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(p) = inner
            .participants
            .iter_mut()
            .find(|p| p.launch_id == s.launch.id)
        {
            p.opted_in = true;
            p.wake = Some(control_wake.clone());
        }
        if !allowed {
            tracing::warn!(
                client = %s.launch.client.name,
                "party audio: non-owner guest refused SetHostOutput; resyncing authoritative state"
            );
            queue_state_for_launch(
                &mut inner,
                &hub.voice_bus,
                &hub.outgoing_pending,
                &s.launch.id,
            );
            return;
        }
    }
    let desired = if cmd.flags & wire_flags::HOST_COUCH_MIRROR != 0 {
        HostOutputMode::CouchMirror
    } else {
        HostOutputMode::RemoteOnly
    };
    let epoch = hub.teardown_epoch.load(Ordering::Acquire);
    hub.enqueue_control_task(ControlTask::SetHostOutput {
        host: Arc::downgrade(h),
        session: Arc::downgrade(s),
        mode: desired,
        epoch,
    });
}

pub(super) fn recompute_active(inner: &mut HubInner) {
    let multi = inner.participants.len() >= 2;
    let mirror = inner.host_output_mode == HostOutputMode::CouchMirror;
    for p in &inner.participants {
        let active = multi || mirror || p.controls.has_non_default_mix();
        p.controls.set_active(active);
    }
}

fn build_wire_state(inner: &HubInner, caller: &Participant, bus: &PartyVoiceBus) -> WireState {
    let mut flags = 0u16;
    if caller.controls.muted() {
        flags |= wire_flags::MUTED;
    }
    if caller.controls.ducking_enabled() {
        flags |= wire_flags::DUCKING_ENABLED;
    }
    if inner.host_output_mode == HostOutputMode::CouchMirror {
        flags |= wire_flags::HOST_COUCH_MIRROR;
    }
    // Active session: DSP fast-path bypass is tracked separately via `controls.is_active()`,
    // while `PARTY_ACTIVE` tells clients the stream's party mixer controls are interactive.
    flags |= wire_flags::PARTY_ACTIVE;
    let slots = inner
        .participants
        .iter()
        .map(|part| {
            let mut sflags = 0u16;
            if part.slot_id == caller.slot_id {
                sflags |= slot_flags::IS_SELF;
            }
            if part.is_owner {
                sflags |= slot_flags::IS_OWNER;
            }
            if let Some(voice) = bus.slot(part.bus_index) {
                if voice.mic_active() {
                    sflags |= slot_flags::MIC_ACTIVE;
                }
                if voice.speaking() {
                    sflags |= slot_flags::SPEAKING;
                }
            }
            let (muted_for_me, gain_q15, pan_q15) = caller
                .controls
                .slot(part.bus_index)
                .filter(|ctrl| ctrl.slot_id() == part.slot_id)
                .map_or((false, UNITY_GAIN_Q15, 0), |ctrl| {
                    (ctrl.muted_for_me(), ctrl.gain_q15(), ctrl.pan_q15())
                });
            if muted_for_me && part.slot_id != caller.slot_id {
                sflags |= slot_flags::MUTED;
            }
            SlotSummary {
                slot_id: part.slot_id,
                flags: sflags,
                gain_q15,
                pan_q15,
            }
        })
        .collect();
    WireState {
        flags,
        revision: inner.revision as u32,
        game_gain_q15: caller.controls.game_gain_q15(),
        voice_gain_q15: caller.controls.voice_gain_q15(),
        duck_depth_q15: caller.controls.duck_depth_q15(),
        target_pan_q15: 0,
        target_slot_id: caller.slot_id,
        slots,
    }
}

pub(super) fn refresh_outgoing_pending(inner: &HubInner, outgoing_pending: &AtomicBool) {
    let any_pending = inner
        .participants
        .iter()
        .any(|part| !part.outgoing.is_empty());
    outgoing_pending.store(any_pending, Ordering::Release);
}

pub(super) fn queue_broadcast(
    inner: &mut HubInner,
    bus: &PartyVoiceBus,
    outgoing_pending: &AtomicBool,
) {
    let encoded: Vec<(usize, Vec<u8>)> = inner
        .participants
        .iter()
        .enumerate()
        .filter(|(_, p)| p.opted_in)
        .filter_map(|(i, p)| {
            let wire = build_wire_state(inner, p, bus);
            wire.encode().map(|bytes| (i, bytes))
        })
        .collect();
    if encoded.is_empty() {
        return;
    }
    outgoing_pending.store(true, Ordering::Release);
    for (i, bytes) in encoded {
        let p = &mut inner.participants[i];
        if p.outgoing.len() >= 8 {
            p.outgoing.pop_front();
        }
        p.outgoing.push_back(bytes);
        if let Some(wake) = &p.wake {
            let _ = wake.send(&[1]);
        }
    }
}

fn queue_state_for_launch(
    inner: &mut HubInner,
    bus: &PartyVoiceBus,
    outgoing_pending: &AtomicBool,
    launch_id: &str,
) {
    let Some(idx) = inner
        .participants
        .iter()
        .position(|p| p.launch_id == launch_id)
    else {
        return;
    };
    if !inner.participants[idx].opted_in {
        return;
    }
    let Some(bytes) = build_wire_state(inner, &inner.participants[idx], bus).encode() else {
        return;
    };
    let p = &mut inner.participants[idx];
    if p.outgoing.len() >= 8 {
        p.outgoing.pop_front();
    }
    p.outgoing.push_back(bytes);
    outgoing_pending.store(true, Ordering::Release);
    if let Some(wake) = &p.wake {
        let _ = wake.send(&[1]);
    }
}
