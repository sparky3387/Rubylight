//! Multi-talker microphone voice tap feeding `PartyHub`'s lock-free `PartyVoiceBus`.
//!
//! `mic.rs` keeps its existing single-speaker virtual microphone handover for Windows in-game
//! VoIP, while this tap decodes every authenticated party participant's microphone stream into
//! its own lock-free `PartyVoiceSlot` ring so couch party chat supports simultaneous multi-talker
//! mixing without ever taking a lock on any stream's audio thread.

use crate::{
    state::{Session, Shared},
    stream::party_audio::PartyHub,
};
use butterpollo_session::mic::{Arrival, Sequencer};
use butterpollo_win_io::audio::OpusDecoder;
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

const IDLE_VOICE: Duration = Duration::from_millis(600);

struct Talker {
    bus_index: usize,
    slot_id: u32,
    generation: u64,
    sequencer: Sequencer,
    decoder: Option<OpusDecoder>,
    last_packet: Instant,
    last_owner_check: Instant,
    idle: bool,
}

/// Per-receiver tap state owned exclusively by the microphone receiver thread (no locks).
#[derive(Default)]
pub(super) struct PartyTap {
    talkers: HashMap<String, Talker>,
    pcm: Vec<f32>,
}

impl PartyTap {
    /// Resolves `(bus_index, slot_id, generation)` for `launch_id`, using the lock-free
    /// generation-checked fast path when valid and evicting stale cached talkers on miss.
    fn resolve_slot(&mut self, hub: &PartyHub, launch_id: &str) -> Option<(usize, u32, u64)> {
        match self.talkers.get(launch_id) {
            Some(existing)
                if hub
                    .voice_bus()
                    .slot(existing.bus_index)
                    .is_some_and(|slot| slot.matches(existing.slot_id, existing.generation)) =>
            {
                Some((existing.bus_index, existing.slot_id, existing.generation))
            }
            _ => {
                let resolved = hub.slot_for_launch(launch_id);
                if resolved.is_none() {
                    self.talkers.remove(launch_id);
                }
                resolved
            }
        }
    }

    /// Decodes `opus` for `session` and pushes mono 48 kHz PCM into its lock-free `PartyVoiceSlot`.
    /// Runs before `mic.rs`'s single-speaker handover refusal so concurrent talkers are mixed in
    /// couch party audio.
    pub(super) fn on_packet(
        &mut self,
        h: &Shared,
        directory: &Path,
        native: bool,
        session: &Session,
        sequence: u16,
        opus: &[u8],
    ) {
        if !native || opus.is_empty() {
            return;
        }
        let Some((bus_index, slot_id, generation)) =
            self.resolve_slot(&h.party_audio, &session.launch.id)
        else {
            return;
        };
        let now = Instant::now();
        let talker = if let Some(existing) = self.talkers.get_mut(&session.launch.id) {
            existing
        } else {
            self.talkers
                .entry(session.launch.id.clone())
                .or_insert_with(|| Talker {
                    bus_index,
                    slot_id,
                    generation,
                    sequencer: Sequencer::default(),
                    decoder: None,
                    last_packet: now,
                    last_owner_check: now,
                    idle: false,
                })
        };
        talker.bus_index = bus_index;
        talker.slot_id = slot_id;
        talker.generation = generation;
        talker.last_packet = now;
        talker.idle = false;
        let arrival = talker.sequencer.arrive(sequence);
        if arrival == Arrival::Late {
            return;
        }
        if talker.decoder.is_none() {
            match OpusDecoder::new(directory) {
                Ok(decoder) => talker.decoder = Some(decoder),
                Err(_) => return,
            }
        }
        let Some(decoder) = talker.decoder.as_mut() else {
            return;
        };
        self.pcm.clear();
        if matches!(arrival, Arrival::Restart) {
            decoder.reset();
        }
        if let Arrival::AfterLoss { missing } = arrival {
            for _ in 1..missing.min(4) {
                let _ = decoder.decode(None, false, &mut self.pcm);
            }
            if decoder.decode(Some(opus), true, &mut self.pcm).is_err() {
                let _ = decoder.decode(None, false, &mut self.pcm);
            }
        }
        if decoder.decode(Some(opus), false, &mut self.pcm).is_err() {
            let _ = decoder.decode(None, false, &mut self.pcm);
        }
        if !self.pcm.is_empty() {
            h.party_audio
                .push_voice_pcm(bus_index, slot_id, generation, &self.pcm);
        }
    }

    /// Whether any party talker currently needs periodic silence/idle sweeps.
    pub(super) fn has_talkers(&self) -> bool {
        !self.talkers.is_empty()
    }

    /// Marks silent talkers idle and evicts ended sessions.
    pub(super) fn sweep(&mut self, h: &Shared) {
        self.sweep_hub(&h.party_audio, Instant::now());
    }

    fn sweep_hub(&mut self, hub: &PartyHub, now: Instant) {
        let bus = hub.voice_bus();
        self.talkers.retain(|launch_id, talker| {
            let slot_still_matches = bus
                .slot(talker.bus_index)
                .is_some_and(|slot| slot.matches(talker.slot_id, talker.generation));
            if !slot_still_matches {
                return false;
            }
            let elapsed = now.saturating_duration_since(talker.last_packet);
            if elapsed < IDLE_VOICE {
                // Active talker (< 600 ms since last packet): stay lock-free on every 20 ms sweep.
                return true;
            }
            // Before marking idle (or periodically while idle), verify this exact `launch_id` still
            // owns `(bus_index, slot_id, generation)` so a fast reconnect / slot reuse evicts the
            // ghost talker without ever clearing the new occupant's `speaking` flag.
            if !talker.idle || now.saturating_duration_since(talker.last_owner_check) >= IDLE_VOICE
            {
                if hub.slot_for_launch(launch_id)
                    != Some((talker.bus_index, talker.slot_id, talker.generation))
                {
                    return false;
                }
                talker.last_owner_check = now;
                if !talker.idle {
                    hub.mark_voice_idle(talker.bus_index, talker.slot_id, talker.generation);
                    talker.idle = true;
                }
            }
            true
        });
        hub.flush_vad_broadcast();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use butterpollo_media_policy::rtsp::Negotiated;
    use butterpollo_session::session::Role;

    #[test]
    fn sweep_evicts_ghost_talker_on_reused_slot_without_clearing_new_talker_speaking() {
        let f = Fixture::new();
        let hub = PartyHub::new();

        let mut old_client = f.client(0);
        old_client.uuid = "guest-a".into();
        let old_session = Session::new(f.launch(old_client, Role::Stream), Negotiated::default());
        let old_id = old_session.launch.id.clone();
        let (old_slot_id, _) = hub.register_stream(&old_session);
        let (bus_index, resolved_id, old_gen) = hub.slot_for_launch(&old_id).unwrap();
        assert_eq!(resolved_id, old_slot_id);

        let t0 = Instant::now();
        let mut tap = PartyTap::default();
        tap.talkers.insert(
            old_id.clone(),
            Talker {
                bus_index,
                slot_id: old_slot_id,
                generation: old_gen,
                sequencer: Sequencer::default(),
                decoder: None,
                last_packet: t0,
                last_owner_check: t0,
                idle: false,
            },
        );

        // Old session disconnects and a new session immediately reuses the exact same `(bus_index, slot_id)`.
        hub.unregister_stream(&old_id, &f.host.directory);
        let mut new_client = f.client(0);
        new_client.uuid = "guest-b".into();
        let new_session = Session::new(f.launch(new_client, Role::Stream), Negotiated::default());
        let new_id = new_session.launch.id.clone();
        let (new_slot_id, _) = hub.register_stream(&new_session);
        let (_, _, new_gen) = hub.slot_for_launch(&new_id).unwrap();
        assert_eq!(
            hub.slot_for_launch(&new_id),
            Some((bus_index, new_slot_id, new_gen))
        );
        assert_eq!(new_slot_id, old_slot_id);
        assert!(new_gen > old_gen);

        // New occupant actively speaks.
        hub.push_voice_pcm(bus_index, new_slot_id, new_gen, &[0.5f32; 240]);
        assert!(hub.voice_bus().slot(bus_index).unwrap().speaking());

        // Sweeping after IDLE_VOICE must evict the ended talker and leave `new_session` speaking.
        tap.sweep_hub(&hub, t0 + IDLE_VOICE + Duration::from_millis(50));
        assert!(!tap.talkers.contains_key(&old_id));
        assert!(hub.voice_bus().slot(bus_index).unwrap().speaking());
    }

    #[test]
    fn aba_slot_reuse_rejects_old_session_packets_and_stale_generation_ops() {
        let f = Fixture::new();
        let hub = &f.host.party_audio;

        let mut old_client = f.client(0);
        old_client.uuid = "aba-old".into();
        let old_session = Session::new(f.launch(old_client, Role::Stream), Negotiated::default());
        let old_id = old_session.launch.id.clone();
        let (old_slot_id, _) = hub.register_stream(&old_session);
        let (bus_index, _, old_gen) = hub.slot_for_launch(&old_id).unwrap();

        let t0 = Instant::now();
        let mut tap = PartyTap::default();
        tap.talkers.insert(
            old_id.clone(),
            Talker {
                bus_index,
                slot_id: old_slot_id,
                generation: old_gen,
                sequencer: Sequencer::default(),
                decoder: None,
                last_packet: t0,
                last_owner_check: t0,
                idle: false,
            },
        );

        // Old session unregisters (e.g., audio thread exit while video/mic session is still live),
        // and a new session reuses the exact same `(bus_index, slot_id)`.
        hub.unregister_stream(&old_id, &f.host.directory);
        let mut new_client = f.client(0);
        new_client.uuid = "aba-new".into();
        let new_session = Session::new(f.launch(new_client, Role::Stream), Negotiated::default());
        let new_id = new_session.launch.id.clone();
        let (new_slot_id, _) = hub.register_stream(&new_session);
        let (_, _, new_gen) = hub.slot_for_launch(&new_id).unwrap();
        assert_eq!(new_slot_id, old_slot_id);
        assert!(new_gen > old_gen);

        // Old session's mic packet must miss the lock-free generation fast path, find no launch
        // slot, evict the stale talker entry, and never inject PCM into `new_session`'s slot.
        assert_eq!(tap.resolve_slot(hub, &old_id), None);
        assert!(!tap.talkers.contains_key(&old_id));

        // Re-seed stale talker and verify `on_packet` also evicts it without touching new slot.
        tap.talkers.insert(
            old_id.clone(),
            Talker {
                bus_index,
                slot_id: old_slot_id,
                generation: old_gen,
                sequencer: Sequencer::default(),
                decoder: None,
                last_packet: t0,
                last_owner_check: t0,
                idle: false,
            },
        );
        tap.on_packet(
            &f.host,
            &f.host.directory,
            true,
            &old_session,
            1,
            &[0xAA, 0xBB],
        );
        assert!(!tap.talkers.contains_key(&old_id));
        assert!(!hub.voice_bus().slot(bus_index).unwrap().mic_active());

        // Even a direct stale-generation push cannot cross-inject into `new_session`'s slot.
        hub.push_voice_pcm(bus_index, old_slot_id, old_gen, &[0.75f32; 240]);
        let slot = hub.voice_bus().slot(bus_index).unwrap();
        assert!(!slot.mic_active());
        assert!(!slot.speaking());

        // New occupant pushes voice; stale `mark_voice_idle` and `< IDLE_VOICE` sweep cannot
        // disturb the new occupant, while immediate sweep evicts any remaining stale talker.
        hub.push_voice_pcm(bus_index, new_slot_id, new_gen, &[0.5f32; 240]);
        assert!(slot.speaking());
        hub.mark_voice_idle(bus_index, old_slot_id, old_gen);
        assert!(slot.speaking());

        tap.talkers.insert(
            old_id.clone(),
            Talker {
                bus_index,
                slot_id: old_slot_id,
                generation: old_gen,
                sequencer: Sequencer::default(),
                decoder: None,
                last_packet: t0,
                last_owner_check: t0,
                idle: false,
            },
        );
        tap.sweep_hub(hub, t0 + Duration::from_millis(20));
        assert!(!tap.talkers.contains_key(&old_id));
        assert!(slot.speaking());
    }
}
