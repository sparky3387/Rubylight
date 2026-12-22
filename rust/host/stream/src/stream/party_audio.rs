//! Host Couch Party Audio coordinator (`PartyHub`), `0x554C` control dispatcher,
//! multi-client slot registry, and host PC couch-speaker mirror lifecycle.

mod api;
mod control;
mod mirror;
#[cfg(test)]
mod tests;
mod worker;

use crate::state::{Session, Shared};
use butterpollo_media_policy::audio_dsp::party::{MAX_SLOTS, PartyControls, PartyVoiceBus};
use butterpollo_session::session::{Launch, Role};
use butterpollo_win_io::audio_party_route::{self, CouchMirror, CouchMirrorRing};
use rubylight_native_api::party_audio::HostOutputMode;
use rubylight_protocol::party_audio;
use std::{
    collections::{HashMap, VecDeque},
    net::UdpSocket,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) use control::{handle_control, send_outgoing};
use control::{queue_broadcast, recompute_active, refresh_outgoing_pending};
use worker::{ControlTask, ControlWorker, run_control_task};

const WARNING_MIRROR: &str = "party_audio_mirror";
const VAD_BROADCAST_MIN_INTERVAL: Duration = Duration::from_millis(120);
const MIRROR_UNAVAILABLE_MSG: &str = "Could not play on PC speakers while streaming (device busy or disconnected). Headphones and remote devices continue normally.";
const MIRROR_ALREADY_ON_SPEAKERS_MSG: &str = "PC audio is already playing directly on your speakers (host audio enabled, game-only capture, or no virtual audio sink active).";
const MIRROR_OWNER_ONLY_MSG: &str =
    "Only the device hosting this session can change PC speaker output.";

#[derive(Clone, Copy)]
struct SavedOwnerMix {
    game_gain_q15: u16,
    voice_gain_q15: u16,
    duck_depth_q15: u16,
    ducking_enabled: bool,
    muted: bool,
}

struct Participant {
    /// Physical index in `PartyVoiceBus` (`0..MAX_SLOTS`).
    bus_index: usize,
    /// Stable logical slot ID (`1..=MAX_SLOTS`).
    slot_id: u32,
    /// Monotonic `PartyVoiceSlot` generation when this participant was assigned.
    generation: u64,
    launch_id: String,
    client_uuid: String,
    device_name: String,
    app_id: u32,
    is_owner: bool,
    opted_in: bool,
    controls: Arc<PartyControls>,
    outgoing: VecDeque<Vec<u8>>,
    wake: Option<Arc<UdpSocket>>,
}

struct MirrorTap {
    owner_launch_id: Option<String>,
    ring: Arc<CouchMirrorRing>,
}

#[derive(Default)]
struct HubInner {
    participants: Vec<Participant>,
    /// The single designated owner stream allowed to feed the SPSC `CouchMirrorRing`.
    owner_launch_id: Option<String>,
    host_output_mode: HostOutputMode,
    mirror: Option<CouchMirror>,
    mirror_generation: u64,
    mirror_fault: Option<String>,
    owner_recall: HashMap<(String, u32), SavedOwnerMix>,
    revision: u64,
    last_vad_broadcast: Option<Instant>,
}

/// Per-peer Couch Party Audio (`0x554C`) opt-in/registration state cached on `ControlPeer`
/// so 1000 Hz control-loop passes for stock or idle clients avoid `BTreeMap` lookups and
/// `PartyHub::inner` mutex acquisitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::stream) enum PeerPartyAudio {
    /// Client did not opt in via `rlPartyAudio=1` (or stream is not `Role::Stream`) and has
    /// not sent a `0x554C` control packet.
    #[default]
    Ignored,
    /// Opted-in `Role::Stream` peer that still needs one-time stream registration and
    /// `control_wake` attachment.
    NeedsWake,
    /// Opted-in peer registered in `PartyHub` with `control_wake` attached.
    Active,
}

impl PeerPartyAudio {
    pub(in crate::stream) fn from_launch<P, A>(launch: &Launch<P, A>) -> Self {
        if launch.role == Role::Stream
            && party_audio::requested(
                launch
                    .options
                    .get(party_audio::LAUNCH_PARAMETER)
                    .map(String::as_str),
            )
        {
            Self::NeedsWake
        } else {
            Self::Ignored
        }
    }
}

/// Host-wide coordinator for Couch Party Audio slots, mix controls, and PC speaker mirroring.
///
/// Lock order (outermost to innermost): `mirror_lifecycle` -> `inner` -> `mirror_ring`.
/// `worker` is disjoint from the mirror/hub locks and is only held long enough to lazily spawn
/// and enqueue onto the serialized `party-audio-ctl` background worker.
pub struct PartyHub {
    voice_bus: Arc<PartyVoiceBus>,
    mirror_active: AtomicBool,
    vad_broadcast_dirty: AtomicBool,
    outgoing_pending: AtomicBool,
    participant_count: AtomicUsize,
    teardown_epoch: AtomicU64,
    #[cfg(test)]
    logical_mirror_only: AtomicBool,
    mirror_ring: RwLock<Option<MirrorTap>>,
    mirror_lifecycle: Mutex<()>,
    inner: Mutex<HubInner>,
    worker: Mutex<Option<ControlWorker>>,
}

impl Default for PartyHub {
    fn default() -> Self {
        Self::new()
    }
}

impl PartyHub {
    pub fn new() -> Self {
        Self {
            voice_bus: Arc::new(PartyVoiceBus::new()),
            mirror_active: AtomicBool::new(false),
            vad_broadcast_dirty: AtomicBool::new(false),
            outgoing_pending: AtomicBool::new(false),
            participant_count: AtomicUsize::new(0),
            teardown_epoch: AtomicU64::new(0),
            #[cfg(test)]
            logical_mirror_only: AtomicBool::new(false),
            mirror_ring: RwLock::new(None),
            mirror_lifecycle: Mutex::new(()),
            inner: Mutex::new(HubInner::default()),
            worker: Mutex::new(None),
        }
    }

    #[inline]
    fn has_outgoing(&self) -> bool {
        self.outgoing_pending.load(Ordering::Acquire)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn logical_mirror_only_for_test(&self) -> bool {
        #[cfg(test)]
        {
            self.logical_mirror_only.load(Ordering::Relaxed)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn enqueue_control_task(&self, task: ControlTask) {
        let mut guard = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            match ControlWorker::spawn() {
                Ok(worker) => *guard = Some(worker),
                Err(error) => {
                    drop(guard);
                    tracing::warn!(%error, "party-audio-ctl worker did not start; running inline");
                    run_control_task(task);
                    return;
                }
            }
        }
        if let Some(worker) = guard.as_ref() {
            worker.push(task);
        }
    }

    /// Non-blocking stream unregistration for the shared ENet control thread.
    /// Offloads `mirror_lifecycle`, `CouchMirror` thread join, and WASAPI COM recovery onto
    /// the serialized `party-audio-ctl` worker while preserving FIFO order with `SetHostOutput`.
    pub(crate) fn unregister_stream_async(&self, h: &Shared, launch_id: &str) {
        if self.participant_count.load(Ordering::Acquire) == 0 {
            return;
        }
        self.enqueue_control_task(ControlTask::UnregisterStream {
            host: Arc::downgrade(h),
            launch_id: launch_id.to_owned(),
        });
    }

    pub fn voice_bus(&self) -> &Arc<PartyVoiceBus> {
        &self.voice_bus
    }

    /// Lock-free hot-path mirror tap called from the owner's audio thread after `CouchAudio::process`.
    /// Executes one relaxed atomic load (0.00 ms) when couch mirroring is off, and admits only the
    /// single designated owner `launch_id` while holding the read guard so `CouchMirrorRing` stays
    /// strictly single-producer even if two non-guest streams briefly overlap during reconnect.
    #[inline]
    pub fn push_mirror(&self, launch_id: &str, samples: &[f32], channels: usize) {
        if !self.mirror_active.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(guard) = self.mirror_ring.try_read()
            && let Some(tap) = guard.as_ref()
            && tap.owner_launch_id.as_deref() == Some(launch_id)
        {
            tap.ring.push_interleaved(samples, channels);
        }
    }

    fn sync_mirror_owner(&self, owner_launch_id: &Option<String>) {
        let mut guard = self
            .mirror_ring
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(tap) = guard.as_mut() {
            tap.owner_launch_id = owner_launch_id.clone();
        }
    }

    /// Registers a live `Role::Stream` session (idempotent) and returns its `(slot_id, controls)`.
    /// Non-stream sessions such as `Role::RemoteMonitor` are ignored.
    pub fn register_stream(&self, s: &Session) -> (u32, Arc<PartyControls>) {
        if s.launch.role != Role::Stream {
            return (0, Arc::new(PartyControls::new()));
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = inner
            .participants
            .iter()
            .find(|p| p.launch_id == s.launch.id)
        {
            return (existing.slot_id, existing.controls.clone());
        }
        let Some(bus_index) =
            (0..MAX_SLOTS).find(|idx| !inner.participants.iter().any(|p| p.bus_index == *idx))
        else {
            return (0, Arc::new(PartyControls::new()));
        };
        let slot_id = (bus_index as u32) + 1;
        let is_owner = s.launch.guest().is_none();
        let opted_in = party_audio::requested(
            s.launch
                .options
                .get(party_audio::LAUNCH_PARAMETER)
                .map(String::as_str),
        );
        let controls = Arc::new(PartyControls::new());
        controls.set_self_slot_id(slot_id);
        if is_owner
            && let Some(saved) = inner
                .owner_recall
                .get(&(s.launch.client.uuid.clone(), s.launch.app_id))
                .copied()
        {
            controls.set_own_mix(
                saved.game_gain_q15,
                saved.voice_gain_q15,
                saved.duck_depth_q15,
                saved.ducking_enabled,
                saved.muted,
            );
        }
        let generation = self
            .voice_bus
            .slot(bus_index)
            .map_or(0, |slot| slot.assign(slot_id));
        inner.participants.push(Participant {
            bus_index,
            slot_id,
            generation,
            launch_id: s.launch.id.clone(),
            client_uuid: s.launch.client.uuid.clone(),
            device_name: s.launch.client.name.clone(),
            app_id: s.launch.app_id,
            is_owner,
            opted_in,
            controls: controls.clone(),
            outgoing: VecDeque::new(),
            wake: None,
        });
        self.participant_count
            .store(inner.participants.len(), Ordering::Release);
        if is_owner {
            inner.owner_launch_id = Some(s.launch.id.clone());
            self.sync_mirror_owner(&inner.owner_launch_id);
        }
        inner.revision = inner.revision.wrapping_add(1);
        recompute_active(&mut inner);
        queue_broadcast(&mut inner, &self.voice_bus, &self.outgoing_pending);
        (slot_id, controls)
    }

    /// Unregisters a stream when its audio thread or control peer ends. Stops PC speaker
    /// mirroring and restores the speaker journal when the last stream exits.
    pub fn unregister_stream(&self, launch_id: &str, directory: &Path) {
        let _lifecycle = self
            .mirror_lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (dropped_mirror, became_empty) = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(pos) = inner
                .participants
                .iter()
                .position(|p| p.launch_id == launch_id)
            else {
                return;
            };
            let removed = inner.participants.remove(pos);
            self.participant_count
                .store(inner.participants.len(), Ordering::Release);
            if let Some(slot) = self.voice_bus.slot(removed.bus_index) {
                slot.assign(0);
            }
            for other in &inner.participants {
                if let Some(ctrl) = other.controls.slot(removed.bus_index) {
                    ctrl.reset(0);
                }
            }
            if inner.owner_launch_id.as_deref() == Some(launch_id) {
                inner.owner_launch_id = inner
                    .participants
                    .iter()
                    .rev()
                    .find(|p| p.is_owner)
                    .map(|p| p.launch_id.clone());
                self.sync_mirror_owner(&inner.owner_launch_id);
            }
            inner.revision = inner.revision.wrapping_add(1);
            recompute_active(&mut inner);
            if inner.participants.is_empty() {
                inner.host_output_mode = HostOutputMode::RemoteOnly;
                inner.mirror_fault = None;
                inner.mirror_generation = inner.mirror_generation.wrapping_add(1);
                self.mirror_active.store(false, Ordering::Release);
                self.outgoing_pending.store(false, Ordering::Release);
                *self
                    .mirror_ring
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                (inner.mirror.take(), true)
            } else {
                queue_broadcast(&mut inner, &self.voice_bus, &self.outgoing_pending);
                refresh_outgoing_pending(&inner, &self.outgoing_pending);
                (None, false)
            }
        };
        drop(dropped_mirror);
        if became_empty {
            #[cfg(any(test, feature = "test-support"))]
            if self.logical_mirror_only_for_test() {
                return;
            }
            let _ = audio_party_route::recover(directory);
        }
    }

    /// Stops any active mirror thread and runs crash-safe speaker recovery on app stop / shutdown.
    pub fn teardown(&self, directory: &Path) {
        self.teardown_epoch.fetch_add(1, Ordering::AcqRel);
        let _lifecycle = self
            .mirror_lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mirror = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.host_output_mode = HostOutputMode::RemoteOnly;
            inner.mirror_fault = None;
            inner.mirror_generation = inner.mirror_generation.wrapping_add(1);
            self.mirror_active.store(false, Ordering::Release);
            *self
                .mirror_ring
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
            inner.mirror.take()
        };
        drop(mirror);
        if let Err(error) = audio_party_route::recover(directory) {
            tracing::warn!(%error, "party-audio speaker recovery failed during teardown");
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .participants
            .is_empty()
    }

    /// Looks up `(bus_index, slot_id, generation)` for a live launch ID (used by `mic/party_tap.rs`).
    pub fn slot_for_launch(&self, launch_id: &str) -> Option<(usize, u32, u64)> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner
            .participants
            .iter()
            .find(|p| p.launch_id == launch_id)
            .map(|p| (p.bus_index, p.slot_id, p.generation))
    }

    /// Pushes decoded mono 48 kHz voice PCM directly into the lock-free voice slot ring, and
    /// broadcasts a rate-limited `0x554C StateSync` off any stream audio thread on `(mic_active,
    /// speaking)` edge transitions so live speaking LEDs update immediately.
    pub fn push_voice_pcm(&self, bus_index: usize, slot_id: u32, generation: u64, pcm: &[f32]) {
        if let Some(slot) = self.voice_bus.slot(bus_index)
            && slot.push_mono_for(slot_id, generation, pcm) == Some(true)
        {
            self.broadcast_vad_edge();
        }
    }

    /// Marks a slot's microphone as idle (no recent speech) and broadcasts an edge update if
    /// `speaking` cleared.
    pub fn mark_voice_idle(&self, bus_index: usize, slot_id: u32, generation: u64) {
        if let Some(slot) = self.voice_bus.slot(bus_index)
            && slot.set_mic_idle_for(slot_id, generation) == Some(true)
        {
            self.broadcast_vad_edge();
        }
    }

    fn broadcast_vad_edge(&self) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner
            .last_vad_broadcast
            .is_some_and(|last| now.saturating_duration_since(last) < VAD_BROADCAST_MIN_INTERVAL)
        {
            self.vad_broadcast_dirty.store(true, Ordering::Release);
            return;
        }
        self.vad_broadcast_dirty.store(false, Ordering::Release);
        inner.last_vad_broadcast = Some(now);
        inner.revision = inner.revision.wrapping_add(1);
        queue_broadcast(&mut inner, &self.voice_bus, &self.outgoing_pending);
    }

    /// Whether a rate-limited VAD broadcast is waiting for its cooldown window to elapse.
    pub fn has_pending_vad_broadcast(&self) -> bool {
        self.vad_broadcast_dirty.load(Ordering::Acquire)
    }

    /// Flushes any rate-limited `(mic_active, speaking)` edge transition once the cooldown window
    /// elapses so a brief speech burst never leaves a speaking LED stuck on. Fast-paths with a
    /// single atomic load when clean so steady-state 20 ms sweeps never take `self.inner`.
    pub fn flush_vad_broadcast(&self) {
        if !self.vad_broadcast_dirty.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.vad_broadcast_dirty.load(Ordering::Relaxed)
            || inner.last_vad_broadcast.is_some_and(|last| {
                now.saturating_duration_since(last) < VAD_BROADCAST_MIN_INTERVAL
            })
        {
            return;
        }
        self.vad_broadcast_dirty.store(false, Ordering::Release);
        inner.last_vad_broadcast = Some(now);
        inner.revision = inner.revision.wrapping_add(1);
        queue_broadcast(&mut inner, &self.voice_bus, &self.outgoing_pending);
    }

    /// Ensures all live `Role::Stream` sessions are synced into the participant table.
    pub fn sync_from_sessions(&self, h: &Shared) {
        let live_streams: Vec<Arc<Session>> = {
            let sessions = h.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            sessions
                .active
                .values()
                .filter(|s| !s.stopping() && s.launch.role == Role::Stream)
                .cloned()
                .collect()
        };
        self.sync_from_live_streams(h, &live_streams);
    }

    /// Syncs participant membership from an already-collected slice of live `Role::Stream`
    /// sessions so callers that already locked `h.sessions` do not lock it twice.
    pub fn sync_from_live_streams(&self, h: &Shared, live_streams: &[Arc<Session>]) {
        let stale: Vec<String> = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner
                .participants
                .iter()
                .filter(|p| {
                    !live_streams
                        .iter()
                        .any(|s| !s.stopping() && s.launch.id == p.launch_id)
                })
                .map(|p| p.launch_id.clone())
                .collect()
        };
        for id in stale {
            self.unregister_stream(&id, &h.directory);
        }
        for s in live_streams {
            if !s.stopping() {
                let _ = self.register_stream(s);
            }
        }
    }
}

/// Syncs slot membership from `multiclient` using already-collected live stream sessions.
pub(crate) fn sync_slots_with_live(h: &Shared, live_streams: &[Arc<Session>]) {
    h.party_audio.sync_from_live_streams(h, live_streams);
}
