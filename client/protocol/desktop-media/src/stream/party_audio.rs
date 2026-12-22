//! Couch Party Audio runtime state on a desktop stream: `0x554C` control sync, 20 Hz slider
//! coalescing, and Native API (`GET`/`POST /api/native/v1/audio/party`) fallback/enrichment.

use std::time::Instant;

use nightjar_core::control::ClientMessage;
use nightjar_core::control::party_audio::{
    PartyAudioThrottle, guest_slot_command, host_output_command, own_mix_command,
};
use nightjar_core::http::native_api::party_audio::{
    DuckingLevel, HostOutputMode, OwnMixWrite, PartyAudioState as ApiState, PartyAudioWrite,
    SlotMix, SlotUpdate,
};
use nightjar_policy::party_audio::{ducking_to_wire, wire_to_ducking};
use rubylight_protocol::party_audio::{
    PartyAudioState as WireState, flags as wire_flags, gain_q15_to_pct, pan_pct_to_q15,
    pan_q15_to_pct, pct_to_gain_q15, slot_flags,
};

use super::Streaming;
use super::pipeline::{Notice, lock};

/// Background Native API reply for Couch Party Audio, tagged with the issuing request sequence
/// so out-of-order HTTP responses cannot revert newer edits.
pub struct PartyAudioAnswer {
    pub seq: u64,
    pub is_write: bool,
    pub result: Result<ApiState, String>,
}

/// Per-stream Couch Party Audio state owned by [`Streaming`].
pub struct PartyAudio {
    pub enabled: bool,
    pub control_offered: bool,
    pub state: Option<ApiState>,
    pub loading: bool,
    pub error: Option<String>,
    throttle: PartyAudioThrottle,
    next_seq: u64,
    min_accept_seq: u64,
    write_in_flight: bool,
    pending_write: Option<PartyAudioWrite>,
}

impl Default for PartyAudio {
    fn default() -> Self {
        Self::new(false, false)
    }
}

impl PartyAudio {
    pub fn new(enabled: bool, control_offered: bool) -> Self {
        Self {
            enabled,
            control_offered,
            state: None,
            loading: false,
            error: None,
            throttle: PartyAudioThrottle::default(),
            next_seq: 1,
            min_accept_seq: 0,
            write_in_flight: false,
            pending_write: None,
        }
    }

    fn bump_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    fn note_local_edit(&mut self) {
        self.min_accept_seq = self.next_seq;
    }

    fn apply_answer(&mut self, answer: PartyAudioAnswer) -> Option<PartyAudioWrite> {
        if !answer.is_write {
            self.loading = false;
        } else {
            self.write_in_flight = false;
        }
        let next_write = if answer.is_write {
            self.pending_write.take()
        } else {
            None
        };
        let has_pending_write = self.write_in_flight || next_write.is_some();
        match answer.result {
            Ok(state) => {
                let stale_rev = self
                    .state
                    .as_ref()
                    .is_some_and(|cur| state.revision < cur.revision);
                let superseded_by_edit = answer.seq < self.min_accept_seq || has_pending_write;
                if !stale_rev && !superseded_by_edit {
                    self.state = Some(state);
                    self.error = None;
                }
            }
            Err(error) => {
                if answer.seq >= self.min_accept_seq {
                    self.error = Some(error);
                }
            }
        }
        next_write
    }

    /// Merges an authoritative `0x554C StateSync` into the cached rich state.
    /// Returns `true` when an unknown participant slot appeared and a Native API refresh should
    /// fetch its device name.
    pub fn apply_wire(&mut self, wire: &WireState) -> bool {
        if self
            .state
            .as_ref()
            .is_some_and(|cur| u64::from(wire.revision) < cur.revision)
        {
            return false;
        }
        let mut needs_names = false;
        let state = self.state.get_or_insert_with(|| {
            needs_names = true;
            ApiState::default()
        });
        state.revision = u64::from(wire.revision);
        state.active = wire.flags & wire_flags::PARTY_ACTIVE != 0;
        state.caller_slot_id = wire.target_slot_id;
        state.host_output.mode = if wire.flags & wire_flags::HOST_COUCH_MIRROR != 0 {
            HostOutputMode::CouchMirror
        } else {
            HostOutputMode::RemoteOnly
        };
        state.own_mix.game_volume_pct = gain_q15_to_pct(wire.game_gain_q15).min(100);
        state.own_mix.voice_volume_pct = gain_q15_to_pct(wire.voice_gain_q15).min(200);
        state.own_mix.ducking = wire_to_ducking(
            wire.duck_depth_q15,
            wire.flags & wire_flags::DUCKING_ENABLED != 0,
        );
        state.own_mix.muted = wire.flags & wire_flags::MUTED != 0;

        let previous_slots = std::mem::take(&mut state.slots);
        for summary in &wire.slots {
            let prev = previous_slots.iter().find(|s| s.slot_id == summary.slot_id);
            let device_name = match prev {
                Some(existing) if !existing.device_name.is_empty() => existing.device_name.clone(),
                _ => {
                    needs_names = true;
                    format!("Player {}", summary.slot_id)
                }
            };
            let is_self = summary.flags & slot_flags::IS_SELF != 0;
            let is_owner = summary.flags & slot_flags::IS_OWNER != 0;
            if is_self {
                state.caller_is_owner = is_owner;
            }
            state.slots.push(SlotMix {
                slot_id: summary.slot_id,
                device_name,
                is_owner,
                is_self,
                mic_active: summary.flags & slot_flags::MIC_ACTIVE != 0,
                speaking: summary.flags & slot_flags::SPEAKING != 0,
                muted_for_me: !is_self && summary.flags & slot_flags::MUTED != 0,
                volume_pct: gain_q15_to_pct(summary.gain_q15).min(200),
                pan: pan_q15_to_pct(summary.pan_q15),
            });
        }
        needs_names
    }
}

impl Streaming {
    /// Whether this stream offers Couch Party Audio controls (`Feature::PartyAudio`).
    pub fn party_audio_available(&self) -> bool {
        self.party_audio.enabled
    }

    pub fn party_audio_state(&self) -> Option<&ApiState> {
        self.party_audio.state.as_ref()
    }

    pub fn party_audio_loading(&self) -> bool {
        self.party_audio.loading
    }

    pub fn party_audio_error(&self) -> Option<&str> {
        self.party_audio.error.as_deref()
    }

    /// Fetches rich party audio state (`GET /api/native/v1/audio/party`) off the UI thread.
    pub fn refresh_party_audio(&mut self) {
        if !self.party_audio.enabled || self.party_audio.loading {
            return;
        }
        let Some(client) = lock(&self.shared.host_client).clone() else {
            return;
        };
        self.party_audio.loading = true;
        let seq = self.party_audio.bump_seq();
        let shared = self.shared.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("party-audio-read".into())
            .spawn(move || {
                let result = client.party_audio().map_err(|e| e.to_string());
                shared.notify(Notice::PartyAudio(PartyAudioAnswer {
                    seq,
                    is_write: false,
                    result,
                }));
            })
        {
            self.party_audio.loading = false;
            self.party_audio.error = Some(err.to_string());
            self.needs_redraw = true;
        }
    }

    /// Applies an own-mix update (20 Hz throttled over `0x554C` when dragging sliders).
    pub fn set_party_own_mix(
        &mut self,
        game_volume_pct: u16,
        voice_volume_pct: u16,
        ducking: DuckingLevel,
        muted: bool,
        continuous: bool,
    ) {
        let game = game_volume_pct.min(100);
        let voice = voice_volume_pct.min(200);
        let rev = if let Some(state) = self.party_audio.state.as_mut() {
            state.own_mix.game_volume_pct = game;
            state.own_mix.voice_volume_pct = voice;
            state.own_mix.ducking = ducking;
            state.own_mix.muted = muted;
            state.revision as u32
        } else {
            0
        };
        self.party_audio.note_local_edit();
        let (duck_depth_q15, ducking_enabled) = ducking_to_wire(ducking);
        let cmd = own_mix_command(
            rev,
            pct_to_gain_q15(game, 100),
            pct_to_gain_q15(voice, 200),
            duck_depth_q15,
            ducking_enabled,
            muted,
        );
        if self.party_audio.control_offered {
            let now = Instant::now();
            let to_send = if continuous {
                self.party_audio.throttle.push_slider(now, cmd)
            } else {
                self.party_audio.throttle.record_discrete(now, &cmd);
                Some(cmd)
            };
            if let Some(cmd) = to_send {
                let _ = self.session.send(ClientMessage::PartyAudio(cmd));
            }
        } else if !continuous {
            self.post_party_audio_write(PartyAudioWrite {
                own_mix: Some(OwnMixWrite {
                    game_volume_pct: Some(game),
                    voice_volume_pct: Some(voice),
                    ducking: Some(ducking),
                    muted: Some(muted),
                }),
                slot_updates: Vec::new(),
                host_output_mode: None,
            });
        }
    }

    /// Applies a per-guest mute/volume/pan override (only affects this device's own mix).
    pub fn set_party_guest_slot(
        &mut self,
        slot_id: u32,
        muted_for_me: bool,
        volume_pct: u16,
        pan: i16,
        continuous: bool,
    ) {
        let volume = volume_pct.min(200);
        let pan = pan.clamp(-100, 100);
        let rev = if let Some(state) = self.party_audio.state.as_mut() {
            if let Some(slot) = state
                .slots
                .iter_mut()
                .find(|s| s.slot_id == slot_id && !s.is_self)
            {
                slot.muted_for_me = muted_for_me;
                slot.volume_pct = volume;
                slot.pan = pan;
            }
            state.revision as u32
        } else {
            0
        };
        self.party_audio.note_local_edit();
        let cmd = guest_slot_command(
            rev,
            slot_id,
            muted_for_me,
            pct_to_gain_q15(volume, 200),
            pan_pct_to_q15(pan),
        );
        if self.party_audio.control_offered {
            let now = Instant::now();
            let to_send = if continuous {
                self.party_audio.throttle.push_slider(now, cmd)
            } else {
                self.party_audio.throttle.record_discrete(now, &cmd);
                Some(cmd)
            };
            if let Some(cmd) = to_send {
                let _ = self.session.send(ClientMessage::PartyAudio(cmd));
            }
        } else if !continuous {
            self.post_party_audio_write(PartyAudioWrite {
                own_mix: None,
                slot_updates: vec![SlotUpdate {
                    slot_id,
                    muted_for_me: Some(muted_for_me),
                    volume_pct: Some(volume),
                    pan: Some(pan),
                }],
                host_output_mode: None,
            });
        }
    }

    /// Toggles host PC couch-speaker mirror output (owner-only; host enforces authorization).
    pub fn set_party_host_output(&mut self, couch_mirror: bool) {
        let rev = self
            .party_audio
            .state
            .as_ref()
            .map_or(0, |s| s.revision as u32);
        if self.party_audio.control_offered {
            let cmd = host_output_command(rev, couch_mirror);
            let _ = self.session.send(ClientMessage::PartyAudio(cmd));
            self.refresh_party_audio();
        } else {
            self.post_party_audio_write(PartyAudioWrite {
                own_mix: None,
                slot_updates: Vec::new(),
                host_output_mode: Some(if couch_mirror {
                    HostOutputMode::CouchMirror
                } else {
                    HostOutputMode::RemoteOnly
                }),
            });
        }
    }

    /// Flushes any coalesced slider updates whose 50 ms throttle window elapsed.
    pub(super) fn poll_party_audio(&mut self) {
        if !self.party_audio.control_offered || !self.party_audio.throttle.has_pending() {
            return;
        }
        for cmd in self.party_audio.throttle.poll_due(Instant::now()) {
            let _ = self.session.send(ClientMessage::PartyAudio(cmd));
        }
    }

    /// Flushes all pending throttled slider edits immediately when leaving the Party Audio page or
    /// closing the Control Center so the final dragged value is never stranded in the throttle.
    pub fn flush_party_audio(&mut self) {
        if !self.party_audio.control_offered || !self.party_audio.throttle.has_pending() {
            return;
        }
        for cmd in self.party_audio.throttle.flush_all(Instant::now()) {
            let _ = self.session.send(ClientMessage::PartyAudio(cmd));
        }
    }

    /// Handles a `0x554C StateSync` event received on the control stream.
    pub(super) fn party_audio_wire_sync(&mut self, wire: WireState) {
        if self.party_audio.apply_wire(&wire) {
            self.refresh_party_audio();
        }
        self.needs_redraw = true;
    }

    /// Handles the background Native API read/write reply.
    pub(super) fn party_audio_answered(&mut self, answer: PartyAudioAnswer) {
        if let Some(pending) = self.party_audio.apply_answer(answer) {
            self.post_party_audio_write(pending);
        }
        self.needs_redraw = true;
    }

    fn post_party_audio_write(&mut self, write: PartyAudioWrite) {
        if self.party_audio.write_in_flight {
            merge_party_audio_write(
                self.party_audio
                    .pending_write
                    .get_or_insert_with(Default::default),
                write,
            );
            return;
        }
        let Some(client) = lock(&self.shared.host_client).clone() else {
            return;
        };
        let seq = self.party_audio.bump_seq();
        self.party_audio.min_accept_seq = self.party_audio.min_accept_seq.max(seq);
        self.party_audio.write_in_flight = true;
        let shared = self.shared.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("party-audio-write".into())
            .spawn(move || {
                let result = client.write_party_audio(&write).map_err(|e| e.to_string());
                shared.notify(Notice::PartyAudio(PartyAudioAnswer {
                    seq,
                    is_write: true,
                    result,
                }));
            })
        {
            self.party_audio.write_in_flight = false;
            self.party_audio.error = Some(err.to_string());
            self.needs_redraw = true;
        }
    }
}

fn merge_party_audio_write(target: &mut PartyAudioWrite, incoming: PartyAudioWrite) {
    if incoming.own_mix.is_some() {
        target.own_mix = incoming.own_mix;
    }
    if incoming.host_output_mode.is_some() {
        target.host_output_mode = incoming.host_output_mode;
    }
    for update in incoming.slot_updates {
        if let Some(existing) = target
            .slot_updates
            .iter_mut()
            .find(|s| s.slot_id == update.slot_id)
        {
            *existing = update;
        } else {
            target.slot_updates.push(update);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_protocol::party_audio::SlotSummary;

    #[test]
    fn send_echo_decode_round_trip_preserves_slider_percentages_without_ratcheting() {
        let mut party = PartyAudio::new(true, true);
        for (game, voice, slot_vol, pan) in [
            (0u16, 0u16, 0u16, -100i16),
            (25, 50, 50, -35),
            (50, 100, 125, 0),
            (75, 150, 175, 45),
            (100, 200, 200, 100),
        ] {
            let (duck_depth_q15, duck_on) = ducking_to_wire(DuckingLevel::Subtle);
            let own_cmd = own_mix_command(
                1,
                pct_to_gain_q15(game, 100),
                pct_to_gain_q15(voice, 200),
                duck_depth_q15,
                duck_on,
                false,
            );
            let slot_cmd = guest_slot_command(
                1,
                2,
                false,
                pct_to_gain_q15(slot_vol, 200),
                pan_pct_to_q15(pan),
            );
            let echoed = WireState {
                flags: wire_flags::PARTY_ACTIVE | wire_flags::DUCKING_ENABLED,
                revision: 2,
                game_gain_q15: own_cmd.game_gain_q15,
                voice_gain_q15: own_cmd.voice_gain_q15,
                duck_depth_q15: own_cmd.duck_depth_q15,
                target_pan_q15: 0,
                target_slot_id: 1,
                slots: vec![SlotSummary {
                    slot_id: 2,
                    flags: slot_flags::MIC_ACTIVE,
                    gain_q15: slot_cmd.voice_gain_q15,
                    pan_q15: slot_cmd.target_pan_q15,
                }],
            };
            party.apply_wire(&echoed);
            let state = party.state.as_ref().unwrap();
            assert_eq!(state.own_mix.game_volume_pct, game);
            assert_eq!(state.own_mix.voice_volume_pct, voice);
            assert_eq!(state.own_mix.ducking, DuckingLevel::Subtle);
            assert_eq!(state.slots[0].volume_pct, slot_vol);
            assert_eq!(state.slots[0].pan, pan);
        }
    }

    #[test]
    fn out_of_order_answers_and_stale_revisions_are_rejected_and_writes_coalesce() {
        let mut party = PartyAudio::new(true, false);
        party.loading = true;
        let read_seq = party.bump_seq();
        let mut initial = ApiState {
            revision: 5,
            ..ApiState::default()
        };
        initial.own_mix.muted = false;
        assert!(
            party
                .apply_answer(PartyAudioAnswer {
                    seq: read_seq,
                    is_write: false,
                    result: Ok(initial),
                })
                .is_none()
        );
        assert!(!party.loading);
        assert_eq!(party.state.as_ref().unwrap().revision, 5);

        // Start a refresh (seq=2), then perform a local optimistic edit (bumps min_accept_seq=3).
        party.loading = true;
        let stale_read_seq = party.bump_seq();
        party.state.as_mut().unwrap().own_mix.muted = true;
        party.note_local_edit();
        let write_seq = party.bump_seq();
        party.write_in_flight = true;
        party.min_accept_seq = party.min_accept_seq.max(write_seq);

        // Stale read (seq=2, same revision=5, muted=false) must NOT revert optimistic muted=true.
        let mut stale_read = ApiState {
            revision: 5,
            ..ApiState::default()
        };
        stale_read.own_mix.muted = false;
        assert!(
            party
                .apply_answer(PartyAudioAnswer {
                    seq: stale_read_seq,
                    is_write: false,
                    result: Ok(stale_read),
                })
                .is_none()
        );
        assert!(!party.loading);
        assert!(party.state.as_ref().unwrap().own_mix.muted);

        // Newer write reply (seq=3, revision=6) succeeds.
        let mut committed = ApiState {
            revision: 6,
            ..ApiState::default()
        };
        committed.own_mix.muted = true;
        assert!(
            party
                .apply_answer(PartyAudioAnswer {
                    seq: write_seq,
                    is_write: true,
                    result: Ok(committed),
                })
                .is_none()
        );
        assert_eq!(party.state.as_ref().unwrap().revision, 6);

        // Lower-revision reply (even with a newer seq) is rejected.
        let newer_seq = party.bump_seq();
        let mut regressed = ApiState {
            revision: 5,
            ..ApiState::default()
        };
        regressed.own_mix.muted = false;
        assert!(
            party
                .apply_answer(PartyAudioAnswer {
                    seq: newer_seq,
                    is_write: false,
                    result: Ok(regressed),
                })
                .is_none()
        );
        assert_eq!(party.state.as_ref().unwrap().revision, 6);
        assert!(party.state.as_ref().unwrap().own_mix.muted);

        // Pending write coalescing merges own_mix, host_output_mode, and per-slot updates.
        let mut pending = PartyAudioWrite::default();
        merge_party_audio_write(
            &mut pending,
            PartyAudioWrite {
                own_mix: Some(OwnMixWrite {
                    game_volume_pct: Some(50),
                    ..Default::default()
                }),
                slot_updates: vec![SlotUpdate {
                    slot_id: 2,
                    volume_pct: Some(100),
                    ..Default::default()
                }],
                host_output_mode: Some(HostOutputMode::CouchMirror),
            },
        );
        merge_party_audio_write(
            &mut pending,
            PartyAudioWrite {
                own_mix: Some(OwnMixWrite {
                    game_volume_pct: Some(80),
                    ..Default::default()
                }),
                slot_updates: vec![SlotUpdate {
                    slot_id: 2,
                    volume_pct: Some(125),
                    ..Default::default()
                }],
                host_output_mode: None,
            },
        );
        assert_eq!(pending.own_mix.unwrap().game_volume_pct, Some(80));
        assert_eq!(pending.host_output_mode, Some(HostOutputMode::CouchMirror));
        assert_eq!(pending.slot_updates.len(), 1);
        assert_eq!(pending.slot_updates[0].volume_pct, Some(125));
    }
}
