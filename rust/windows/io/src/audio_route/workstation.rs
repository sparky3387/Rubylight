//! Read-only Windows audio preflight for a local RDP provider. A device
//! matching a known virtual endpoint is only a candidate, never proof of
//! ownership, exclusivity, isolation or safe behavior on device loss.
//!
//! [`CandidatePin`] keeps that diagnostic strictly read-only: it inspects the
//! current audio topology, registers local endpoint notifications, and later
//! only confirms that the exact same candidate devices and evidence remain.
//! It never opens streams, redirects audio, launches anything, writes
//! configuration, records audio or changes Windows settings, and its success
//! is not an authorization claim or product enablement.

mod adapter;
mod child;
mod properties;
mod readback;
mod silence;
mod volume;
pub use child::{ChildPlaybackPin, InterruptedPlayback};
pub use properties::{CallbackTimes, PropertyChanges, SilenceWindow};

use super::{
    Endpoint,
    notify::{EndpointWatch, NotifyFilter, PropertyWake, Wake},
    policy, steam_microphone,
};
use crate::os_helpers::ComGuard;
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{
    cell::RefCell,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::ThreadId,
};
use windows::{
    Win32::{
        Foundation::PROPERTYKEY,
        Media::{
            Audio::{
                DEVICE_STATE_ACTIVE, EDataFlow, HWAVEIN, HWAVEOUT, eCapture, eRender,
                waveInGetNumDevs, waveInMessage, waveOutGetNumDevs, waveOutMessage,
            },
            Multimedia::{DRV_QUERYFUNCTIONINSTANCEID, DRV_QUERYFUNCTIONINSTANCEIDSIZE},
        },
        System::Com::{
            CoTaskMemFree, STGM_READ,
            StructuredStorage::{PropVariantClear, PropVariantToGUID, PropVariantToStringAlloc},
        },
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
    core::GUID,
};

#[derive(Debug, Serialize)]
pub struct Candidates {
    pub active: usize,
    pub wave_mapped: usize,
    pub known_virtual: usize,
    pub nondefault_mapped_virtual: usize,
    pub all_defaults_known: bool,
    pub wave_inventory_complete: bool,
}

#[derive(Debug, Serialize)]
pub struct AudioInventory {
    pub render: Candidates,
    pub capture: Candidates,
}

pub fn inventory() -> Result<AudioInventory> {
    let _com = ComGuard::new()?;
    Ok(AudioInventory {
        render: inspect(true)?,
        capture: inspect(false)?,
    })
}

fn inspect(render: bool) -> Result<Candidates> {
    let flow = if render { eRender } else { eCapture };
    let before = policy::defaults_for(flow)?;
    let endpoints = policy::endpoints_for(flow)?;
    // SAFETY: These two queries take no arguments and open no streams.
    let count = || unsafe {
        if render {
            waveOutGetNumDevs()
        } else {
            waveInGetNumDevs()
        }
    };
    let n = count();
    ensure!(n <= 256, "unexpected audio device count");
    let ids = (0..n).map(|id| wave_id(render, id)).collect::<Vec<_>>();
    ensure!(
        count() == n && before == policy::defaults_for(flow)?,
        "audio routing changed during the workstation check"
    );
    Ok(classify(render, &endpoints, &before, &ids))
}

fn classify(
    render: bool,
    endpoints: &[Endpoint],
    defaults: &[Option<String>; 3],
    wave: &[Option<String>],
) -> Candidates {
    let mut result = Candidates {
        active: endpoints.len(),
        wave_mapped: 0,
        known_virtual: 0,
        nondefault_mapped_virtual: 0,
        all_defaults_known: defaults.iter().all(|role| {
            role.as_ref().is_some_and(|id| {
                !id.is_empty() && endpoints.iter().any(|e| e.id.eq_ignore_ascii_case(id))
            })
        }),
        wave_inventory_complete: wave.iter().all(Option::is_some),
    };
    for device in endpoints {
        let mapped = !device.id.is_empty()
            && wave
                .iter()
                .flatten()
                .filter(|id| id.eq_ignore_ascii_case(&device.id))
                .count()
                == 1;
        result.wave_mapped += usize::from(mapped);
        let virtual_hint = if render {
            device.virtual_sink
        } else {
            steam_microphone(std::slice::from_ref(device)).is_some()
        };
        if !virtual_hint {
            continue;
        }
        result.known_virtual += 1;
        if mapped
            && result.wave_inventory_complete
            && result.all_defaults_known
            && !device.default
            && !defaults
                .iter()
                .flatten()
                .any(|id| id.eq_ignore_ascii_case(&device.id))
        {
            result.nondefault_mapped_virtual += 1;
        }
    }
    result
}

/// Stable diagnostic labels. Driver errors may contain device or user data.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PinRefusal {
    Com,
    Watch,
    Inventory,
    Notification,
    UnstableInventory,
    RenderCandidate,
    CaptureCandidate,
    DefaultOutput,
    DefaultMicrophone,
    SharedContainer,
    SharedEndpoint,
    DefaultContainer,
    Unknown,
}

impl std::fmt::Display for PinRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "workstation audio check failed at {self:?}")
    }
}

impl std::error::Error for PinRefusal {}

/// A read-only record of the exact candidate playback and recording
/// endpoints seen on one long-lived thread. Success proves only that the same
/// candidate devices remained unambiguous across the checks; it never proves
/// isolation, ownership, exclusive routing or authorization, and it enables
/// nothing.
pub struct CandidatePin {
    owner: ThreadId,
    state: RefCell<PinCore>,
    watch: TopologyWatch,
}

struct TopologyWatch {
    events: Arc<AtomicU64>,
    silence: Option<Arc<SilentProperties>>,
    // Dropped before `_com` so COM remains initialized while unregistering.
    volume: Option<volume::Watch>,
    monitor: Option<readback::Monitor>,
    _watch: EndpointWatch,
    _com: ComGuard,
    _not_send: PhantomData<Rc<()>>,
}

/// Only used for a bounded diagnostic with silent buffers. Property events
/// during stream setup disqualify an unchanged-route result, but must not
/// tear down RDP in the middle of IAudioClient::Initialize. Device arrivals,
/// removals, state changes and defaults still retire the route immediately.
#[derive(Default)]
struct SilentProperties {
    version: AtomicU64,
    evidence: properties::Evidence,
    // Installed once, after startup. Every speaker binding already handed
    // to the desktop owner observes this same cutoff on its next pump.
    interval: std::sync::OnceLock<LiveInterval>,
}

struct LiveInterval {
    version: u64,
    events: std::sync::Weak<AtomicU64>,
}

impl SilentProperties {
    fn listener(self: Arc<Self>, events: Arc<AtomicU64>) -> PropertyWake {
        PropertyWake::observe(move |id, key| {
            // Latch the refusal before doing any diagnostic work.
            self.notify(&events);
            // SAFETY: the OS owns this optional ID for the entire callback.
            unsafe { self.evidence.record(id, key) };
        })
    }

    fn notify(&self, events: &AtomicU64) {
        // Zero until the console has finished all pre-worker checks.
        if self
            .version
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                if n == 0 { None } else { n.checked_add(1) }
            })
            .is_err()
            || self.interval.get().is_some()
        {
            events.store(1, Ordering::SeqCst);
        }
    }

    fn binding_live(&self) -> bool {
        self.interval.get().is_none_or(|interval| {
            interval.events.upgrade().is_some_and(|events| {
                events.load(Ordering::SeqCst) == 0
                    && self.version.load(Ordering::SeqCst) == interval.version
            })
        })
    }
}

enum WatchPurpose {
    Strict,
    Playback(properties::PlaybackProperties),
    SilenceTest,
}

impl TopologyWatch {
    fn start() -> Result<Self> {
        Self::register(WatchPurpose::Strict)
    }

    fn register(purpose: WatchPurpose) -> Result<Self> {
        let _com = ComGuard::new().context(PinRefusal::Com)?;
        let events = Arc::new(AtomicU64::new(0));
        let wake_events = Arc::clone(&events);
        let retire: Wake = Arc::new(move || wake_events.store(1, Ordering::SeqCst));
        let mut silence = None;
        let watch = match purpose {
            WatchPurpose::SilenceTest => {
                let silent = Arc::new(SilentProperties::default());
                silence = Some(silent.clone());
                EndpointWatch::diagnostic(retire.clone(), retire, silent.listener(events.clone()))
            }
            WatchPurpose::Playback(pin) => {
                EndpointWatch::diagnostic(retire.clone(), retire.clone(), pin.listener(retire))
            }
            WatchPurpose::Strict => EndpointWatch::new_filtered(retire, NotifyFilter::All),
        }
        .context(PinRefusal::Watch)?;
        Ok(Self {
            events,
            silence,
            volume: None,
            monitor: None,
            _watch: watch,
            _com,
            _not_send: PhantomData,
        })
    }

    fn snapshot(&self) -> Result<Snapshot> {
        // Even a change during registration invalidates this watch.
        let properties = || {
            self.silence
                .as_ref()
                .map(|s| s.version.load(Ordering::SeqCst))
        };
        let before = properties();
        let snapshot = stable_snapshot(&self.events, 0, read_snapshot)?;
        ensure!(properties() == before, PinRefusal::Notification);
        Ok(snapshot)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.events.load(Ordering::SeqCst) == 0,
            PinRefusal::Notification
        );
        Ok(())
    }
}

/// Both setup rows must refer to the same observation. No device handle,
/// name, identifier, or authority to route audio leaves this check.
pub struct RouteChecks {
    pub playback: Result<(), PinRefusal>,
    pub duplex: Result<(), PinRefusal>,
}

impl RouteChecks {
    pub fn observe() -> Self {
        Self::read().unwrap_or_else(|error| {
            let reason = CandidatePin::refusal(&error);
            Self {
                playback: Err(reason),
                duplex: Err(reason),
            }
        })
    }

    fn read() -> Result<Self> {
        let watch = TopologyWatch::start()?;
        let snapshot = watch.snapshot()?;
        let routes = Self::assess(&snapshot);
        ensure!(watch.snapshot()? == snapshot, PinRefusal::UnstableInventory);
        watch.check()?;
        Ok(routes)
    }

    fn assess(snapshot: &Snapshot) -> Self {
        Self {
            playback: resolve_playback(snapshot)
                .map(|_| ())
                .map_err(|e| CandidatePin::refusal(&e)),
            duplex: resolve(snapshot)
                .map(|_| ())
                .map_err(|e| CandidatePin::refusal(&e)),
        }
    }
}

/// Separate playback-only preflight. It cannot provide a microphone or be
/// used in place of the pair required by the duplex route.
pub struct PlaybackCandidate(CandidatePin);

/// The RDP apartment may only reuse the original private, locally selected
/// speaker ID while the caller owns the notification watch. No COM object
/// crosses apartments. Releasing or invalidating the pin retires every copy.
#[derive(Clone)]
pub(crate) struct SpeakerBinding {
    id: String,
    events: std::sync::Weak<AtomicU64>,
    diagnostic: Option<std::sync::Weak<SilentProperties>>,
}

impl SpeakerBinding {
    pub(crate) fn checked_id(&self) -> Result<&str> {
        ensure!(
            self.events
                .upgrade()
                .is_some_and(|events| events.load(Ordering::SeqCst) == 0)
                && self.diagnostic.as_ref().is_none_or(|weak| {
                    weak.upgrade().is_some_and(|watch| watch.binding_live())
                }),
            "virtual speaker binding retired"
        );
        Ok(&self.id)
    }
}

impl Drop for PlaybackCandidate {
    fn drop(&mut self) {
        self.0.watch.events.store(1, Ordering::SeqCst);
    }
}

impl PlaybackCandidate {
    pub fn acquire() -> Result<Self> {
        CandidatePin::watch(PinCore::playback).map(Self)
    }

    /// Only the supervised playback path can tolerate a volume initialization
    /// after establishing the endpoint. Preflight and diagnostic pins stay strict.
    pub(crate) fn for_feed() -> Result<Self> {
        let properties = properties::PlaybackProperties::default();
        let watch = TopologyWatch::register(WatchPurpose::Playback(properties.clone()))?;
        let mut pin = CandidatePin::from_watch(watch, PinCore::playback)?;
        if let Pinned::Playback(output) = &pin.state.borrow().pinned {
            pin.watch.volume = Some(volume::Watch::start(
                &output.endpoint_id,
                pin.watch.events.clone(),
            )?);
            properties.bind(&output.endpoint_id)?;
        } else {
            bail!(PinRefusal::RenderCandidate);
        }
        pin.watch.monitor = Some(readback::Monitor::start(
            pin.state.borrow().clone(),
            pin.watch.events.clone(),
        )?);
        pin.watch.check()?;
        Ok(Self(pin))
    }

    /// Dedicated diagnostic only. This pin cannot be used for duplex or to
    /// authorize a feed. Normal playback preflight remains strict.
    pub fn for_silence_test() -> Result<Self> {
        let watch = TopologyWatch::register(WatchPurpose::SilenceTest)?;
        CandidatePin::from_watch(watch, PinCore::playback).map(Self)
    }

    pub fn begin_silence_test(&self) -> Result<()> {
        self.recheck()?;
        let properties = self.0.watch.silence.as_ref().context(PinRefusal::Watch)?;
        let endpoint_id = match &self.0.state.borrow().pinned {
            Pinned::Playback(output) => output.endpoint_id.clone(),
            _ => bail!(PinRefusal::RenderCandidate),
        };
        ensure!(
            properties
                .evidence
                .pinned
                .set((endpoint_id, std::time::Instant::now()))
                .is_ok(),
            PinRefusal::Watch
        );
        ensure!(
            properties
                .version
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok(),
            PinRefusal::Watch
        );
        self.recheck()
    }

    /// Include the independent console inventory listener in the same latch.
    pub fn silence_property_watch(&self) -> Result<PropertyWake> {
        let properties = self.0.watch.silence.clone().context(PinRefusal::Watch)?;
        Ok(properties.listener(self.0.watch.events.clone()))
    }

    /// Only an armed probe with exactly zero notifications has no changes.
    pub fn silence_property_changes(&self) -> Result<Option<PropertyChanges>> {
        let properties = self.0.watch.silence.as_ref().context(PinRefusal::Watch)?;
        Ok((properties.version.load(Ordering::SeqCst) != 1)
            .then(|| properties.evidence.report(&properties.version)))
    }

    pub fn recheck(&self) -> Result<()> {
        let result = self.0.recheck();
        if result.is_err() {
            self.0.watch.events.store(1, Ordering::SeqCst);
        }
        result
    }

    /// Only a live feed owns both a topology subscription and an independent
    /// endpoint volume callback. Re-read all controls between full device
    /// enumerations. Uncertainty retires the binding held by the RDP thread.
    pub(crate) fn check_feed(&self) -> Result<()> {
        let pin = &self.0;
        let check = || -> Result<()> {
            ensure!(pin.owner == std::thread::current().id() && !pin.state.borrow().invalid);
            pin.watch.check()?;
            pin.watch
                .monitor
                .as_ref()
                .ok_or(PinRefusal::Watch)?
                .check()?;
            pin.watch
                .volume
                .as_ref()
                .ok_or(PinRefusal::Watch)?
                .recheck()?;
            pin.watch.check()
        };
        let result = check();
        if result.is_err() {
            pin.watch.events.store(1, Ordering::SeqCst);
        }
        result
    }

    /// Compare a locally enumerated Core Audio endpoint without exporting
    /// the waveform ID or accepting a caller-selected route.
    pub fn matches_endpoint(&self, id: &str) -> bool {
        let state = self.0.state.borrow();
        !state.invalid
            && self.0.watch.check().is_ok()
            && matches!(&state.pinned, Pinned::Playback(output) if output.endpoint_id.eq_ignore_ascii_case(id))
    }

    pub(crate) fn speaker_binding(&self) -> Result<SpeakerBinding> {
        let id = self.waveform_id()?;
        let state = self.0.state.borrow();
        let Pinned::Playback(output) = &state.pinned else {
            bail!(PinRefusal::RenderCandidate)
        };
        ensure!(
            state
                .baseline
                .computer
                .as_ref()
                .is_some_and(|host| host.is_speaker(&output.endpoint_id)),
            "dedicated output adapter unavailable"
        );
        self.0.watch.check()?;
        Ok(SpeakerBinding {
            id,
            events: Arc::downgrade(&self.0.watch.events),
            diagnostic: self.0.watch.silence.as_ref().map(Arc::downgrade),
        })
    }

    /// Only the local RDP diagnostics need the original waveform ID.
    /// Never expose it in the serialized inventory or accept it from a peer.
    pub(crate) fn waveform_id(&self) -> Result<String> {
        self.recheck()?;
        let state = self.0.state.borrow();
        let Pinned::Playback(device) = &state.pinned else {
            bail!(PinRefusal::RenderCandidate);
        };
        state
            .baseline
            .render
            .wave
            .iter()
            .flatten()
            .find(|id| id.eq_ignore_ascii_case(&device.endpoint_id))
            .cloned()
            .context(PinRefusal::RenderCandidate)
    }
}

impl CandidatePin {
    /// Return only the stage assigned locally to a refusal, never OS text.
    pub fn refusal(error: &anyhow::Error) -> PinRefusal {
        error
            .downcast_ref::<PinRefusal>()
            .copied()
            .unwrap_or(PinRefusal::Unknown)
    }

    /// Inspect the current audio topology and pin the unique candidate pair.
    /// Keep the value and call [`Self::recheck`] on the same long-lived thread.
    pub fn acquire() -> Result<Self> {
        Self::watch(PinCore::new)
    }

    fn watch(pin: fn(Snapshot, u64) -> Result<PinCore>) -> Result<Self> {
        Self::from_watch(TopologyWatch::start()?, pin)
    }

    fn from_watch(watch: TopologyWatch, pin: fn(Snapshot, u64) -> Result<PinCore>) -> Result<Self> {
        let state = pin(watch.snapshot()?, 0)?;
        watch.check()?;
        Ok(Self {
            owner: std::thread::current().id(),
            state: RefCell::new(state),
            watch,
        })
    }

    /// Confirm that the exact pinned devices and complete evidence are still
    /// unchanged since [`Self::acquire`]. Any notification, topology change,
    /// uncertainty, error or wrong-thread check permanently invalidates the
    /// pin; later checks fail even if the original topology returns.
    pub fn recheck(&self) -> Result<()> {
        if std::thread::current().id() != self.owner {
            self.state.borrow_mut().invalid = true;
            bail!("workstation audio pin must be rechecked on its acquiring thread");
        }
        ensure!(
            !self.state.borrow().invalid,
            "workstation audio pin is stale"
        );
        let result = (|| -> Result<()> {
            let snapshot = self.watch.snapshot()?;
            if let Some(volume) = &self.watch.volume {
                volume.recheck()?;
            }
            self.state
                .borrow_mut()
                .verify(&snapshot, self.watch.events.load(Ordering::SeqCst))?;
            self.watch.check()
        })();
        if result.is_err() {
            self.state.borrow_mut().invalid = true;
        }
        result
    }
}

#[derive(Clone, PartialEq, Eq)]
struct DeviceRecord {
    endpoint_id: String,
    container_id: Option<String>,
    name: String,
    adapter: String,
    virtual_hint: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct DirectionSnapshot {
    endpoints: Vec<DeviceRecord>,
    defaults: [Option<String>; 3],
    wave: Vec<Option<String>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Snapshot {
    computer: Option<adapter::Computer>,
    render: DirectionSnapshot,
    capture: DirectionSnapshot,
}

#[derive(Clone, PartialEq, Eq)]
struct PinnedDevice {
    endpoint_id: String,
    container_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct PinnedPair {
    render: PinnedDevice,
    capture: PinnedDevice,
}

#[derive(Clone, PartialEq, Eq)]
enum Pinned {
    Duplex(PinnedPair),
    Playback(PinnedDevice),
}

#[derive(Clone, PartialEq, Eq)]
struct PinCore {
    baseline: Snapshot,
    pinned: Pinned,
    events: u64,
    invalid: bool,
}

impl PinCore {
    fn new(baseline: Snapshot, events: u64) -> Result<Self> {
        let pinned = Pinned::Duplex(resolve(&baseline)?);
        Ok(Self {
            baseline,
            pinned,
            events,
            invalid: false,
        })
    }

    fn playback(baseline: Snapshot, events: u64) -> Result<Self> {
        let pinned = Pinned::Playback(resolve_playback(&baseline)?);
        Ok(Self {
            baseline,
            pinned,
            events,
            invalid: false,
        })
    }

    fn verify(&mut self, snapshot: &Snapshot, events: u64) -> Result<()> {
        let result = (|| -> Result<()> {
            ensure!(!self.invalid, "workstation audio pin is no longer valid");
            ensure!(
                events == self.events,
                "audio topology notifications changed since the workstation audio pin"
            );
            ensure!(
                snapshot == &self.baseline,
                "audio routing changed since the workstation audio pin"
            );
            let current = match self.pinned {
                Pinned::Duplex(_) => Pinned::Duplex(resolve(snapshot)?),
                Pinned::Playback(_) => Pinned::Playback(resolve_playback(snapshot)?),
            };
            ensure!(
                current == self.pinned,
                "pinned audio endpoints changed; the pin was not re-resolved"
            );
            Ok(())
        })();
        if result.is_err() {
            self.invalid = true;
        }
        result
    }
}

fn stable_snapshot(
    events: &AtomicU64,
    expected: u64,
    mut read: impl FnMut() -> Result<Snapshot>,
) -> Result<Snapshot> {
    ensure!(
        events.load(Ordering::SeqCst) == expected,
        PinRefusal::Notification
    );
    let first = read().context(PinRefusal::Inventory)?;
    let second = read().context(PinRefusal::Inventory)?;
    ensure!(
        events.load(Ordering::SeqCst) == expected,
        PinRefusal::Notification
    );
    ensure!(first == second, PinRefusal::UnstableInventory);
    Ok(first)
}

fn read_snapshot() -> Result<Snapshot> {
    let render = read_direction(true)?;
    let capture = read_direction(false)?;
    let computer = adapter::Computer::observe(&render, &capture);
    Ok(Snapshot {
        computer,
        render,
        capture,
    })
}

fn read_direction(render: bool) -> Result<DirectionSnapshot> {
    let flow = if render { eRender } else { eCapture };
    let defaults_before = child::verified_defaults(flow)?;
    let endpoints = read_endpoints(flow)?;
    let n = wave_count(render);
    ensure!(n <= 256, "unexpected audio device count");
    let wave = (0..n).map(|id| wave_id(render, id)).collect::<Vec<_>>();
    ensure!(
        wave_count(render) == n,
        "audio routing changed during the workstation audio check"
    );
    let defaults_after = child::verified_defaults(flow)?;
    ensure!(
        defaults_before == defaults_after,
        "audio routing changed during the workstation audio check"
    );
    Ok(DirectionSnapshot {
        endpoints,
        defaults: defaults_before,
        wave,
    })
}

fn wave_count(render: bool) -> u32 {
    // SAFETY: These two queries take no arguments and open no streams.
    unsafe {
        if render {
            waveOutGetNumDevs()
        } else {
            waveInGetNumDevs()
        }
    }
}

const FRIENDLY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const ADAPTER: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822),
    pid: 2,
};
/// PKEY_Device_ContainerId: the physical/virtual device container when Windows
/// exposes it, preferred as the strong device identity over friendly names.
const CONTAINER: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c),
    pid: 2,
};

fn read_endpoints(flow: EDataFlow) -> Result<Vec<DeviceRecord>> {
    let render = flow == eRender;
    let enumerator = policy::enumerator()?;
    // SAFETY: COM is initialized on this thread for the pin's lifetime, the
    // enumerator and returned interfaces are live, and every call only reads
    // endpoint properties without opening streams or changing system state.
    unsafe {
        let list = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        let count = list.GetCount()?;
        ensure!(count <= 256, "unexpected audio device count");
        let mut devices = Vec::with_capacity(count as usize);
        for index in 0..count {
            let device = list.Item(index)?;
            ensure!(
                device.GetState()?.0 == DEVICE_STATE_ACTIVE.0,
                "audio endpoint state changed during the workstation audio check"
            );
            let endpoint_id = policy::device_id(&device)?;
            let store = device.OpenPropertyStore(STGM_READ)?;
            let name = property_text(&store, &FRIENDLY).unwrap_or_default();
            let adapter = property_text(&store, &ADAPTER).unwrap_or_default();
            let container_id = property_container(&store);
            let virtual_hint = known_virtual_hint(render, &name, &adapter);
            devices.push(DeviceRecord {
                endpoint_id,
                container_id,
                name,
                adapter,
                virtual_hint,
            });
        }
        Ok(devices)
    }
}

fn property_text(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: `store` is live, `key` is a static property key, the returned
    // PROPVARIANT is cleared once, and the allocated string is freed once
    // after it is copied.
    unsafe {
        let mut property = store.GetValue(key).ok()?;
        let text = PropVariantToStringAlloc(&property).ok().and_then(|text| {
            let result = text.to_string().ok();
            CoTaskMemFree(Some(text.0.cast()));
            result
        });
        let _ = PropVariantClear(&mut property);
        text
    }
}

fn property_container(store: &IPropertyStore) -> Option<String> {
    // SAFETY: `store` is live, the returned PROPVARIANT is read by
    // PropVariantToGUID and cleared once.
    unsafe {
        let mut property = store.GetValue(&CONTAINER).ok()?;
        let result = PropVariantToGUID(&property)
            .ok()
            .filter(|guid| *guid != GUID::zeroed())
            .map(|guid| format!("{guid:?}"));
        let _ = PropVariantClear(&mut property);
        result
    }
}

fn known_virtual_hint(render: bool, name: &str, adapter: &str) -> bool {
    let needle = if render {
        "steam streaming speakers"
    } else {
        "steam streaming microphone"
    };
    [name, adapter]
        .iter()
        .any(|text| text.to_ascii_lowercase().contains(needle))
}

fn nonempty_norm(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_ascii_lowercase())
}

fn usable_container_id(value: &str) -> Option<String> {
    let id = nonempty_norm(value)?;
    let compact: String = id
        .trim()
        .chars()
        .filter(|ch| !matches!(*ch, '-' | '{' | '}'))
        .collect();
    if compact.len() == 32 && compact.bytes().all(|byte| byte == b'0') {
        return None;
    }
    Some(id)
}

fn valid_render_endpoint_id(id: &str) -> bool {
    let Some(guid) = id
        .strip_prefix("{0.0.0.00000000}.{")
        .and_then(|value| value.strip_suffix('}'))
    else {
        return false;
    };
    guid.len() == 36
        && guid.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
        && guid.bytes().any(|byte| byte != b'-' && byte != b'0')
}

fn is_default_endpoint(direction: &DirectionSnapshot, endpoint: &DeviceRecord) -> bool {
    let Some(endpoint_id) = nonempty_norm(&endpoint.endpoint_id) else {
        return false;
    };
    direction
        .defaults
        .iter()
        .filter_map(|role| role.as_deref().and_then(nonempty_norm))
        .any(|default| default == endpoint_id)
}

enum RouteUse {
    PlaybackOnly,
    DuplexRender,
    DuplexCapture,
}

// The disconnected playback-only check may distinguish separate software
// adapters in the computer container. Defaults and duplex stay strict.
fn validate_candidate(
    snapshot: &Snapshot,
    candidate: &PinnedDevice,
    route: RouteUse,
) -> Result<()> {
    let render = !matches!(route, RouteUse::DuplexCapture);
    let opposite = if render {
        &snapshot.capture
    } else {
        &snapshot.render
    };
    ensure!(
        !opposite.endpoints.iter().any(|endpoint| endpoint
            .endpoint_id
            .eq_ignore_ascii_case(&candidate.endpoint_id)),
        PinRefusal::SharedEndpoint
    );
    let Some(container) = candidate
        .container_id
        .as_deref()
        .and_then(usable_container_id)
    else {
        let refusal = if render {
            PinRefusal::RenderCandidate
        } else {
            PinRefusal::CaptureCandidate
        };
        bail!(refusal);
    };
    let mut missing_evidence = false;
    let mut shares_default = false;
    let mut shares_nondefault = false;
    for (direction_render, direction) in [(true, &snapshot.render), (false, &snapshot.capture)] {
        for endpoint in &direction.endpoints {
            if direction_render == render
                && endpoint
                    .endpoint_id
                    .eq_ignore_ascii_case(&candidate.endpoint_id)
            {
                continue;
            }
            let Some(other) = endpoint
                .container_id
                .as_deref()
                .and_then(usable_container_id)
            else {
                missing_evidence = true;
                continue;
            };
            if other != container {
                continue;
            }
            if is_default_endpoint(direction, endpoint) {
                shares_default = true;
            } else if !matches!(route, RouteUse::PlaybackOnly)
                || !snapshot.computer.as_ref().is_some_and(|computer| {
                    computer.separate_speakers(
                        &container,
                        &candidate.endpoint_id,
                        &endpoint.endpoint_id,
                    )
                })
            {
                shares_nondefault = true;
            }
        }
    }
    ensure!(!shares_default, PinRefusal::DefaultContainer);
    ensure!(!shares_nondefault, PinRefusal::SharedContainer);
    ensure!(!missing_evidence, PinRefusal::Inventory);
    Ok(())
}

fn resolve(snapshot: &Snapshot) -> Result<PinnedPair> {
    let render = resolve_direction(&snapshot.render, true)?;
    let capture = resolve_direction(&snapshot.capture, false)?;
    ensure!(
        render.container_id != capture.container_id,
        PinRefusal::SharedContainer
    );
    validate_candidate(snapshot, &render, RouteUse::DuplexRender)?;
    validate_candidate(snapshot, &capture, RouteUse::DuplexCapture)?;
    Ok(PinnedPair { render, capture })
}

// A recording device need not be provisioned for playback. It still cannot
// alias the output, including via another, nondefault endpoint on the same
// hardware. Candidate and sibling container evidence is required by the same
// shared check used by duplex.
fn resolve_playback(snapshot: &Snapshot) -> Result<PinnedDevice> {
    let output = resolve_direction(&snapshot.render, true)?;
    if !snapshot.capture.endpoints.is_empty()
        || !snapshot.capture.wave.is_empty()
        || snapshot.capture.defaults.iter().any(Option::is_some)
    {
        validate_inventory(&snapshot.capture, "recording").context(PinRefusal::Inventory)?;
    }
    validate_candidate(snapshot, &output, RouteUse::PlaybackOnly)?;
    Ok(output)
}

fn validate_inventory(direction: &DirectionSnapshot, flow: &str) -> Result<()> {
    ensure!(
        !direction.wave.is_empty(),
        "workstation audio pin requires complete {flow} waveform enumeration"
    );
    let mut wave_ids = Vec::with_capacity(direction.wave.len());
    for entry in &direction.wave {
        let id = entry.as_deref().and_then(nonempty_norm).ok_or_else(|| {
            anyhow::anyhow!("workstation audio pin requires complete {flow} waveform enumeration")
        })?;
        ensure!(
            !wave_ids.contains(&id),
            "workstation audio pin requires unambiguous {flow} waveform IDs"
        );
        wave_ids.push(id);
    }
    let mut endpoint_ids = Vec::with_capacity(direction.endpoints.len());
    for device in &direction.endpoints {
        let id = nonempty_norm(&device.endpoint_id).ok_or_else(|| {
            anyhow::anyhow!("workstation audio pin requires complete {flow} endpoint enumeration")
        })?;
        ensure!(
            !endpoint_ids.contains(&id),
            "workstation audio pin requires unambiguous {flow} endpoint identities"
        );
        endpoint_ids.push(id);
    }
    // Both namespaces must describe the same set. A matching virtual pair
    // alone could hide a missing or substituted physical default.
    ensure!(
        endpoint_ids.len() == wave_ids.len() && endpoint_ids.iter().all(|id| wave_ids.contains(id)),
        "workstation audio pin requires matching {flow} endpoint and waveform inventories"
    );
    for role in &direction.defaults {
        let id = role.as_deref().and_then(nonempty_norm).ok_or_else(|| {
            anyhow::anyhow!("workstation audio pin requires all three {flow} default roles")
        })?;
        ensure!(
            endpoint_ids.contains(&id),
            "workstation audio pin requires known {flow} default endpoints"
        );
    }
    Ok(())
}

fn resolve_direction(direction: &DirectionSnapshot, render: bool) -> Result<PinnedDevice> {
    let (flow, unavailable, in_use) = if render {
        (
            "playback",
            PinRefusal::RenderCandidate,
            PinRefusal::DefaultOutput,
        )
    } else {
        (
            "recording",
            PinRefusal::CaptureCandidate,
            PinRefusal::DefaultMicrophone,
        )
    };
    validate_inventory(direction, flow).context(unavailable)?;
    let mut virtual_devices = direction
        .endpoints
        .iter()
        .filter(|device| device.virtual_hint);
    let device = virtual_devices.next().context(unavailable)?;
    ensure!(virtual_devices.next().is_none(), unavailable);
    let endpoint_id = nonempty_norm(&device.endpoint_id).context(unavailable)?;
    if render {
        ensure!(valid_render_endpoint_id(&endpoint_id), unavailable);
    }
    // Attribute a default conflict only after proving which endpoint the
    // waveform ID denotes. Ambiguous inventories keep the generic refusal.
    ensure!(!is_default_endpoint(direction, device), in_use);
    let container_id = device
        .container_id
        .as_deref()
        .and_then(usable_container_id)
        .context(unavailable)?;
    Ok(PinnedDevice {
        endpoint_id,
        container_id: Some(container_id),
    })
}

// The RDP control documents the wave device's function-instance ID. Match it
// against the Core Audio ID without assuming wave enumeration order or
// opening a device. See "Device Roles for Legacy Windows Multimedia Applications".
fn wave_id(render: bool, index: u32) -> Option<String> {
    // SAFETY: Both DRV_QUERY messages take a device index cast to a wave
    // handle. The first pointer targets a DWORD byte count. The second
    // points to the exact number of writable bytes reported by the first.
    unsafe {
        let message = |kind, ptr: usize, len: usize| {
            let device = index as usize as *mut std::ffi::c_void;
            if render {
                waveOutMessage(Some(HWAVEOUT(device)), kind, ptr, len)
            } else {
                waveInMessage(Some(HWAVEIN(device)), kind, Some(ptr), Some(len))
            }
        };
        let mut size = 0u32;
        if message(
            DRV_QUERYFUNCTIONINSTANCEIDSIZE,
            std::ptr::addr_of_mut!(size) as usize,
            0,
        ) != 0
            || !(4..=65536).contains(&size)
            || !size.is_multiple_of(2)
        {
            return None;
        }
        let mut text = vec![0xffffu16; size as usize / 2];
        if message(
            DRV_QUERYFUNCTIONINSTANCEID,
            text.as_mut_ptr() as usize,
            size as usize,
        ) != 0
            || text.pop() != Some(0)
            || text.contains(&0)
        {
            return None;
        }
        String::from_utf16(&text).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_notifications_only_get_counted_during_the_silence_exercise() {
        let changed = AtomicU64::new(0);
        SilentProperties::default().notify(&changed);
        assert_eq!(changed.load(Ordering::SeqCst), 1);
        let events = AtomicU64::new(0);
        let properties = SilentProperties::default();
        properties.version.store(1, Ordering::SeqCst);
        properties.notify(&events);
        properties.notify(&events);
        assert_eq!(properties.version.load(Ordering::SeqCst), 3);
        assert_eq!(events.load(Ordering::SeqCst), 0);
        properties.version.store(u64::MAX, Ordering::SeqCst);
        properties.notify(&events);
        assert_eq!(events.load(Ordering::SeqCst), 1);
    }

    const RENDER_VIRTUAL_ID: &str = "{0.0.0.00000000}.{12345678-9123-4567-89ab-cdef12345678}";
    const RENDER_REPLACEMENT_ID: &str = "{0.0.0.00000000}.{87654321-4321-7654-89ab-123456789abc}";

    #[test]
    fn only_a_unique_nondefault_wave_mapping_is_a_candidate() {
        let device = |id: &str, virtual_sink: bool| Endpoint {
            id: id.into(),
            name: "private".into(),
            adapter: String::new(),
            description: String::new(),
            default: !virtual_sink,
            virtual_sink,
        };
        let endpoints = [device("one", false), device("two", true)];
        let known = std::array::from_fn(|_| Some("ONE".to_owned()));
        let wave = [Some("TWO".into()), Some("one".into())];
        let good = classify(true, &endpoints, &known, &wave);
        assert_eq!(good.wave_mapped, 2);
        assert_eq!(good.nondefault_mapped_virtual, 1);
        assert!(!serde_json::to_string(&good).unwrap().contains("private"));
        for role in [Some("two".into()), None, Some("unknown".into())] {
            let mut defaults = known.clone();
            defaults[2] = role;
            assert_eq!(
                classify(true, &endpoints, &defaults, &wave).nondefault_mapped_virtual,
                0
            );
        }
        let mut duplicate = wave.to_vec();
        duplicate.push(wave[0].clone());
        assert_eq!(
            classify(true, &endpoints, &known, &duplicate).nondefault_mapped_virtual,
            0
        );
        duplicate[2] = None;
        assert_eq!(
            classify(true, &endpoints, &known, &duplicate).nondefault_mapped_virtual,
            0
        );
        assert_eq!(classify(false, &endpoints, &known, &wave).known_virtual, 0);
    }

    #[test]
    fn speaker_binding_retires_on_notification_or_watch_loss() {
        for notification in [false, true] {
            let events = Arc::new(AtomicU64::new(0));
            let original = SpeakerBinding {
                id: RENDER_VIRTUAL_ID.into(),
                events: Arc::downgrade(&events),
                diagnostic: None,
            };
            let copy = original.clone();
            assert!(copy.checked_id().is_ok());
            if notification {
                events.store(1, Ordering::SeqCst);
            } else {
                drop(events);
            }
            assert!(copy.checked_id().is_err());
            assert!(original.checked_id().is_err());
        }
    }

    #[test]
    fn existing_speaker_bindings_adopt_the_strict_interval_and_cannot_rearm() {
        for loss in 0..5 {
            let events = Arc::new(AtomicU64::default());
            let diagnostic = Arc::new(SilentProperties::default());
            let binding = SpeakerBinding {
                id: RENDER_VIRTUAL_ID.into(),
                events: Arc::downgrade(&events),
                diagnostic: Some(Arc::downgrade(&diagnostic)),
            };
            let owner = binding.clone();
            diagnostic.version.store(1, Ordering::SeqCst);
            diagnostic.notify(&events);
            assert_eq!(diagnostic.version.load(Ordering::SeqCst), 2);
            assert!(owner.checked_id().is_ok());
            let strict = Arc::new(AtomicU64::default());
            assert!(
                diagnostic
                    .interval
                    .set(LiveInterval {
                        version: 2,
                        events: Arc::downgrade(&strict),
                    })
                    .is_ok()
            );
            assert!(owner.checked_id().is_ok());
            match loss {
                0 => diagnostic.notify(&events),
                1 => strict.store(1, Ordering::SeqCst),
                2 => drop(strict),
                // Covers a callback racing installation, before event latching.
                3 => diagnostic.version.store(3, Ordering::SeqCst),
                _ => {
                    drop(diagnostic);
                    assert!(owner.checked_id().is_err());
                    assert!(binding.checked_id().is_err());
                    continue;
                }
            }
            assert!(owner.checked_id().is_err());
            let replacement = Arc::new(AtomicU64::default());
            assert!(
                diagnostic
                    .interval
                    .set(LiveInterval {
                        version: diagnostic.version.load(Ordering::SeqCst),
                        events: Arc::downgrade(&replacement),
                    })
                    .is_err()
            );
            assert!(binding.checked_id().is_err());
            assert!(owner.checked_id().is_err());
        }
    }

    fn device_record(id: &str, container: Option<&str>, hint: bool) -> DeviceRecord {
        DeviceRecord {
            endpoint_id: id.into(),
            container_id: container.map(str::to_owned),
            name: "same friendly name".into(),
            adapter: "same adapter".into(),
            virtual_hint: hint,
        }
    }

    pub(super) fn valid_snapshot() -> Snapshot {
        Snapshot {
            computer: None,
            render: DirectionSnapshot {
                endpoints: vec![
                    device_record("render-default", Some("container-render-default"), false),
                    device_record(RENDER_VIRTUAL_ID, Some("container-render-virtual"), true),
                ],
                defaults: std::array::from_fn(|_| Some("render-default".into())),
                wave: vec![
                    Some("render-default".into()),
                    Some(RENDER_VIRTUAL_ID.into()),
                ],
            },
            capture: DirectionSnapshot {
                endpoints: vec![
                    device_record("capture-default", Some("container-capture-default"), false),
                    device_record("capture-virtual", Some("container-capture-virtual"), true),
                ],
                defaults: std::array::from_fn(|_| Some("capture-default".into())),
                wave: vec![
                    Some("capture-default".into()),
                    Some("capture-virtual".into()),
                ],
            },
        }
    }

    fn duplex_refusal(snapshot: &Snapshot) -> PinRefusal {
        CandidatePin::refusal(&resolve(snapshot).err().unwrap())
    }

    fn playback_refusal(snapshot: &Snapshot) -> PinRefusal {
        CandidatePin::refusal(&resolve_playback(snapshot).err().unwrap())
    }

    #[test]
    fn playback_is_pinned_without_requiring_a_virtual_microphone() {
        let mut snapshot = valid_snapshot();
        let id = "{0.0.0.00000000}.{12345678-9123-4567-89ab-cdef12345678}";
        snapshot.render.endpoints[1].endpoint_id = id.to_uppercase();
        snapshot.render.wave[1] = Some(id.into());
        snapshot.capture.endpoints.pop();
        snapshot.capture.wave.pop();
        let routes = RouteChecks::assess(&snapshot);
        assert!(routes.playback.is_ok());
        assert_eq!(routes.duplex, Err(PinRefusal::CaptureCandidate));
        assert!(PinCore::new(snapshot.clone(), 0).is_err());
        let mut pin = PinCore::playback(snapshot.clone(), 0).unwrap();
        pin.verify(&snapshot, 0).unwrap();
        let mut changed = snapshot.clone();
        changed.capture.endpoints[0].container_id =
            snapshot.render.endpoints[1].container_id.clone();
        assert!(resolve_playback(&changed).is_err());
        assert!(pin.verify(&changed, 0).is_err());
        assert!(pin.verify(&snapshot, 0).is_err());

        snapshot.capture.endpoints.clear();
        snapshot.capture.wave.clear();
        snapshot.capture.defaults = Default::default();
        let mut pin = PinCore::playback(snapshot.clone(), 0).unwrap();
        assert!(pin.verify(&snapshot, 1).is_err());
        assert!(pin.verify(&snapshot, 0).is_err());
    }

    #[test]
    fn playback_refuses_aliases_default_switches_and_ambiguous_routes() {
        let mut base = valid_snapshot();
        let id = "{0.0.0.00000000}.{12345678-9123-4567-89ab-cdef12345678}";
        base.render.endpoints[1].endpoint_id = id.into();
        base.render.wave[1] = Some(id.into());
        assert!(resolve_playback(&base).is_ok());
        for bad in [
            "default",
            "none",
            "\0",
            "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}",
        ] {
            let mut s = base.clone();
            s.render.endpoints[1].endpoint_id = bad.into();
            s.render.wave[1] = Some(bad.into());
            assert!(resolve_playback(&s).is_err());
        }
        for role in 0..3 {
            let mut s = base.clone();
            s.render.defaults[role] = Some(id.into());
            assert!(resolve_playback(&s).is_err());
        }
        let mut s = base.clone();
        s.capture.endpoints[1].endpoint_id = id.into();
        s.capture.wave[1] = Some(id.into());
        assert!(resolve_playback(&s).is_err());
        let mut s = base.clone();
        s.capture.endpoints[1].container_id = None;
        assert!(resolve_playback(&s).is_err());
        let mut s = base.clone();
        s.render.endpoints[1].container_id = None;
        assert!(resolve_playback(&s).is_err());
        let mut s = base;
        s.capture.endpoints[1].container_id = s.render.endpoints[1].container_id.clone();
        let error = resolve_playback(&s).err().unwrap();
        assert_eq!(CandidatePin::refusal(&error), PinRefusal::SharedContainer);
    }

    #[test]
    fn distinct_usable_container_ids_are_accepted_by_both_routes() {
        let mut snapshot = valid_snapshot();
        snapshot.render.endpoints[1].container_id =
            Some("11111111-2222-3333-4444-555555555555".to_uppercase());
        snapshot.capture.endpoints[1].container_id =
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into());
        assert!(resolve(&snapshot).is_ok());
        assert!(resolve_playback(&snapshot).is_ok());
    }

    #[test]
    fn missing_or_zero_container_evidence_fails_closed() {
        let zero = "00000000-0000-0000-0000-000000000000";
        for bad in [
            None,
            Some(zero.to_owned()),
            Some(zero.to_uppercase()),
            Some("  ".to_owned()),
        ] {
            let mut render = valid_snapshot();
            render.render.endpoints[1].container_id = bad.clone();
            assert_eq!(duplex_refusal(&render), PinRefusal::RenderCandidate);
            assert_eq!(playback_refusal(&render), PinRefusal::RenderCandidate);

            let mut capture = valid_snapshot();
            capture.capture.endpoints[1].container_id = bad.clone();
            assert_eq!(duplex_refusal(&capture), PinRefusal::CaptureCandidate);
            assert_eq!(playback_refusal(&capture), PinRefusal::Inventory);

            let mut render_sibling = valid_snapshot();
            render_sibling.render.endpoints[0].container_id = bad.clone();
            assert_eq!(duplex_refusal(&render_sibling), PinRefusal::Inventory);
            assert_eq!(playback_refusal(&render_sibling), PinRefusal::Inventory);

            let mut capture_sibling = valid_snapshot();
            capture_sibling.capture.endpoints[0].container_id = bad;
            assert_eq!(duplex_refusal(&capture_sibling), PinRefusal::Inventory);
            assert_eq!(playback_refusal(&capture_sibling), PinRefusal::Inventory);
        }
    }

    #[test]
    fn nondefault_container_aliases_are_rejected_by_both_routes() {
        let mut render_alias = valid_snapshot();
        render_alias.render.endpoints.push(device_record(
            "render-extra",
            Some("container-render-virtual"),
            false,
        ));
        render_alias.render.wave.push(Some("render-extra".into()));
        assert_eq!(duplex_refusal(&render_alias), PinRefusal::SharedContainer);
        assert_eq!(playback_refusal(&render_alias), PinRefusal::SharedContainer);

        let mut opposite_alias = valid_snapshot();
        opposite_alias.capture.endpoints.push(device_record(
            "capture-extra",
            Some("CONTAINER-render-virtual"),
            false,
        ));
        opposite_alias
            .capture
            .wave
            .push(Some("capture-extra".into()));
        assert_eq!(duplex_refusal(&opposite_alias), PinRefusal::SharedContainer);
        assert_eq!(
            playback_refusal(&opposite_alias),
            PinRefusal::SharedContainer
        );

        let mut capture_alias = valid_snapshot();
        capture_alias.capture.endpoints.push(device_record(
            "capture-extra",
            Some("container-capture-virtual"),
            false,
        ));
        capture_alias
            .capture
            .wave
            .push(Some("capture-extra".into()));
        assert_eq!(duplex_refusal(&capture_alias), PinRefusal::SharedContainer);
    }

    #[test]
    fn default_container_guidance_is_preserved_for_both_routes() {
        let mut default_alias = valid_snapshot();
        default_alias.render.endpoints[1].container_id = Some("CONTAINER-render-default".into());
        assert_eq!(duplex_refusal(&default_alias), PinRefusal::DefaultContainer);
        assert_eq!(
            playback_refusal(&default_alias),
            PinRefusal::DefaultContainer
        );

        let mut cross_default_alias = valid_snapshot();
        cross_default_alias.render.endpoints[1].container_id =
            cross_default_alias.capture.endpoints[0]
                .container_id
                .clone();
        assert_eq!(
            duplex_refusal(&cross_default_alias),
            PinRefusal::DefaultContainer
        );
        assert_eq!(
            playback_refusal(&cross_default_alias),
            PinRefusal::DefaultContainer
        );
    }

    #[test]
    fn malformed_render_endpoint_ids_fail_for_the_same_reason_in_both_routes() {
        let base = valid_snapshot();
        assert!(resolve(&base).is_ok());
        assert!(resolve_playback(&base).is_ok());
        for bad in [
            "",
            "  ",
            "default",
            "none",
            "\0",
            "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}",
            "{0.0.00000000}.{12345678-9123-4567-89ab-cdef1234567}",
            "{0.0.0.00000000}.{12345678-9123-4567-89ab-cdef1234567g}",
        ] {
            let mut snapshot = base.clone();
            snapshot.render.endpoints[1].endpoint_id = bad.into();
            snapshot.render.wave[1] = Some(bad.into());
            assert_eq!(
                duplex_refusal(&snapshot),
                PinRefusal::RenderCandidate,
                "duplex refusal for {bad:?}"
            );
            assert_eq!(
                playback_refusal(&snapshot),
                PinRefusal::RenderCandidate,
                "playback refusal for {bad:?}"
            );
        }
    }

    #[test]
    fn candidate_diagnostics_separate_shared_devices_from_missing_evidence() {
        let refusal = |s: Snapshot| CandidatePin::refusal(&resolve(&s).err().unwrap());
        let mut s = valid_snapshot();
        s.capture.endpoints[1].container_id = s.render.endpoints[1].container_id.clone();
        assert_eq!(
            serde_json::to_string(&refusal(s)).unwrap(),
            r#""shared_container""#
        );
        let mut s = valid_snapshot();
        s.render.endpoints[1].container_id = s.capture.endpoints[0].container_id.clone();
        assert_eq!(refusal(s), PinRefusal::DefaultContainer);
        let mut s = valid_snapshot();
        s.capture.endpoints[1].container_id = Some("  ".into());
        assert_eq!(refusal(s), PinRefusal::CaptureCandidate);
        let mut s = valid_snapshot();
        s.render.wave.clear();
        assert_eq!(refusal(s), PinRefusal::RenderCandidate);
        let error = anyhow::anyhow!("sensitive endpoint");
        assert_eq!(CandidatePin::refusal(&error), PinRefusal::Unknown);
    }

    #[test]
    fn acquire_accepts_a_complete_exact_nondefault_pair_and_rechecks_it() {
        let snapshot = valid_snapshot();
        let mut pin = PinCore::new(snapshot.clone(), 7).unwrap();
        assert!(pin.verify(&snapshot, 7).is_ok());
        assert!(pin.verify(&snapshot, 7).is_ok());

        // Case-insensitive exact ID/default matches are Windows' ID semantics.
        let mut mixed_case = snapshot;
        mixed_case.render.wave[1] = Some(RENDER_VIRTUAL_ID.to_uppercase());
        mixed_case.render.defaults[0] = Some("RENDER-DEFAULT".into());
        mixed_case.capture.defaults[2] = Some("Capture-Default".into());
        assert!(resolve(&mixed_case).is_ok());

        // Strong container identity is required; missing evidence fails closed.
        let mut no_container = valid_snapshot();
        no_container.render.endpoints[1].container_id = None;
        no_container.capture.endpoints[1].container_id = None;
        assert_eq!(duplex_refusal(&no_container), PinRefusal::RenderCandidate);
    }

    #[test]
    fn default_flip_in_any_role_invalidates_and_is_sticky() {
        let base = valid_snapshot();
        for (render, role, pinned) in [
            (true, 0, RENDER_VIRTUAL_ID),
            (true, 1, RENDER_VIRTUAL_ID),
            (true, 2, RENDER_VIRTUAL_ID),
            (false, 0, "capture-virtual"),
            (false, 1, "capture-virtual"),
            (false, 2, "capture-virtual"),
        ] {
            let mut pin = PinCore::new(base.clone(), 3).unwrap();
            let mut flipped = base.clone();
            let direction = if render {
                &mut flipped.render
            } else {
                &mut flipped.capture
            };
            direction.defaults[role] = Some(pinned.to_ascii_uppercase());
            let checks = RouteChecks::assess(&flipped);
            if render {
                assert_eq!(checks.duplex, Err(PinRefusal::DefaultOutput));
                assert_eq!(checks.playback, Err(PinRefusal::DefaultOutput));
            } else {
                assert_eq!(checks.duplex, Err(PinRefusal::DefaultMicrophone));
                assert_eq!(checks.playback, Ok(()));
            }
            assert!(pin.verify(&flipped, 3).is_err());
            assert!(
                pin.verify(&base, 3).is_err(),
                "restoring the old defaults must not revive a stale pin"
            );
        }
    }

    #[test]
    fn a_default_hint_without_an_exact_device_match_is_not_a_default_conflict() {
        let mut snapshot = valid_snapshot();
        snapshot.render.defaults[2] = Some(RENDER_VIRTUAL_ID.into());
        snapshot.render.wave.remove(0);
        assert_eq!(playback_refusal(&snapshot), PinRefusal::RenderCandidate);
        let mut snapshot = valid_snapshot();
        snapshot.capture.defaults[0] = Some("capture-virtual".into());
        snapshot.capture.endpoints[0].virtual_hint = true;
        assert_eq!(duplex_refusal(&snapshot), PinRefusal::CaptureCandidate);
    }

    #[test]
    fn unknown_default_roles_are_rejected() {
        let base = valid_snapshot();
        for render in [true, false] {
            for role in 0..3 {
                let pinned = if render {
                    RENDER_VIRTUAL_ID
                } else {
                    "capture-virtual"
                };
                for value in [
                    None,
                    Some(String::new()),
                    Some("not-an-active-endpoint".into()),
                    Some(pinned.into()),
                ] {
                    let mut snapshot = base.clone();
                    let direction = if render {
                        &mut snapshot.render
                    } else {
                        &mut snapshot.capture
                    };
                    direction.defaults[role] = value;
                    assert!(resolve(&snapshot).is_err());
                }
            }
        }
    }

    #[test]
    fn removal_of_a_device_default_or_wave_entry_rejects_and_invalidates() {
        let base = valid_snapshot();
        let cases = [
            |s: &mut Snapshot| {
                s.render.endpoints.remove(1);
            },
            |s: &mut Snapshot| {
                s.capture.endpoints.remove(1);
            },
            |s: &mut Snapshot| {
                s.render.endpoints.remove(0);
            },
            |s: &mut Snapshot| {
                s.render.wave.remove(1);
            },
            |s: &mut Snapshot| {
                s.capture.wave[1] = None;
            },
            |s: &mut Snapshot| {
                s.capture
                    .endpoints
                    .push(device_record("extra-physical", None, false));
            },
        ];
        for mutate in cases {
            let mut changed = base.clone();
            mutate(&mut changed);
            let mut pin = PinCore::new(base.clone(), 0).unwrap();
            assert!(pin.verify(&changed, 0).is_err());
            assert!(
                pin.verify(&base, 0).is_err(),
                "a failed recheck must leave the pin permanently invalid"
            );
        }
    }

    #[test]
    fn replacement_or_identity_change_is_never_silently_reselected() {
        let base = valid_snapshot();

        let mut replaced = base.clone();
        replaced.render.endpoints[1].endpoint_id = RENDER_REPLACEMENT_ID.into();
        replaced.render.wave[1] = Some(RENDER_REPLACEMENT_ID.into());
        assert!(resolve(&replaced).is_ok(), "the replacement alone is valid");
        let mut pin = PinCore::new(base.clone(), 0).unwrap();
        assert!(pin.verify(&replaced, 0).is_err());
        assert!(pin.verify(&base, 0).is_err());

        let mut changed_container = base.clone();
        changed_container.capture.endpoints[1].container_id = Some("other-container".into());
        let mut pin = PinCore::new(base.clone(), 0).unwrap();
        assert!(pin.verify(&changed_container, 0).is_err());
        assert!(pin.verify(&base, 0).is_err());

        // Same friendly name and adapter, different strong identity.
        let mut same_names = base.clone();
        same_names.render.endpoints[1] = device_record(
            RENDER_REPLACEMENT_ID,
            Some("container-render-virtual"),
            true,
        );
        same_names.render.wave[1] = Some(RENDER_REPLACEMENT_ID.into());
        let mut pin = PinCore::new(base.clone(), 0).unwrap();
        assert!(pin.verify(&same_names, 0).is_err());

        // A strong identity that appears where none was observed is uncertainty.
        let mut appeared = base.clone();
        appeared.render.endpoints[1].container_id = Some("container-new".into());
        let mut pin = PinCore::new(base.clone(), 0).unwrap();
        assert!(pin.verify(&appeared, 0).is_err());
    }

    #[test]
    fn ambiguous_or_incomplete_evidence_is_rejected() {
        let base = valid_snapshot();

        let mut two_virtual_render = base.clone();
        two_virtual_render.render.endpoints.push(device_record(
            "render-extra",
            Some("container-extra"),
            true,
        ));
        two_virtual_render
            .render
            .wave
            .push(Some("render-extra".into()));
        assert!(resolve(&two_virtual_render).is_err());

        let mut two_virtual_capture = base.clone();
        two_virtual_capture.capture.endpoints.push(device_record(
            "capture-extra",
            Some("container-extra"),
            true,
        ));
        two_virtual_capture
            .capture
            .wave
            .push(Some("capture-extra".into()));
        assert!(resolve(&two_virtual_capture).is_err());

        let mut hint_without_wave = base.clone();
        hint_without_wave
            .render
            .wave
            .retain(|id| id.as_deref() != Some(RENDER_VIRTUAL_ID));
        assert!(
            resolve(&hint_without_wave).is_err(),
            "a virtual name hint alone must not make a candidate"
        );

        let mut duplicate_wave = base.clone();
        duplicate_wave
            .render
            .wave
            .push(Some(RENDER_VIRTUAL_ID.into()));
        assert!(resolve(&duplicate_wave).is_err());

        let mut incomplete_wave = base.clone();
        incomplete_wave.capture.wave[0] = None;
        assert!(resolve(&incomplete_wave).is_err());

        let mut empty_wave = base.clone();
        empty_wave.render.wave.clear();
        assert!(resolve(&empty_wave).is_err());

        let mut duplicate_endpoint = base.clone();
        duplicate_endpoint
            .capture
            .endpoints
            .push(device_record("capture-virtual", None, false));
        assert!(resolve(&duplicate_endpoint).is_err());

        let mut no_render_candidate = base.clone();
        no_render_candidate.render.endpoints[1].virtual_hint = false;
        assert!(resolve(&no_render_candidate).is_err());

        let mut no_capture_candidate = base.clone();
        no_capture_candidate.capture.endpoints[1].virtual_hint = false;
        assert!(resolve(&no_capture_candidate).is_err());

        let mut empty_strong_id = base.clone();
        empty_strong_id.render.endpoints[1].container_id = Some(String::new());
        assert!(resolve(&empty_strong_id).is_err());
    }

    #[test]
    fn matching_candidates_do_not_hide_inconsistent_default_device_inventories() {
        let mut missing = valid_snapshot();
        missing.render.wave.remove(0);
        assert!(resolve(&missing).is_err());
        let mut wrong = valid_snapshot();
        wrong.capture.wave[0] = Some("unrelated-capture".into());
        assert!(resolve(&wrong).is_err());
    }

    #[test]
    fn a_distinct_endpoint_on_a_console_default_device_is_rejected() {
        let mut same_output = valid_snapshot();
        same_output.render.endpoints[1].container_id = Some("CONTAINER-render-default".into());
        assert!(resolve(&same_output).is_err());
        let mut cross_direction = valid_snapshot();
        cross_direction.capture.endpoints[1].container_id = Some("container-render-default".into());
        assert!(resolve(&cross_direction).is_err());
        let mut other_direction = valid_snapshot();
        let alias_id = RENDER_VIRTUAL_ID.to_uppercase();
        other_direction
            .capture
            .endpoints
            .push(device_record(&alias_id, None, false));
        other_direction.capture.wave.push(Some(alias_id));
        assert!(resolve(&other_direction).is_err());
    }

    #[test]
    fn overlapping_pair_identities_are_rejected() {
        let mut same_container = valid_snapshot();
        same_container.capture.endpoints[1].container_id = Some("container-render-virtual".into());
        assert_eq!(duplex_refusal(&same_container), PinRefusal::SharedContainer);
        assert_eq!(
            playback_refusal(&same_container),
            PinRefusal::SharedContainer
        );

        let mut same_ids = valid_snapshot();
        same_ids.capture.endpoints[1].endpoint_id = RENDER_VIRTUAL_ID.into();
        same_ids.capture.wave[1] = Some(RENDER_VIRTUAL_ID.into());
        assert_eq!(duplex_refusal(&same_ids), PinRefusal::SharedEndpoint);
        assert_eq!(playback_refusal(&same_ids), PinRefusal::SharedEndpoint);
    }

    #[test]
    fn notifications_invalidate_even_when_the_observation_is_identical() {
        let base = valid_snapshot();
        let mut pin = PinCore::new(base.clone(), 10).unwrap();
        assert!(pin.verify(&base, 11).is_err());
        assert!(pin.verify(&base, 10).is_err());
    }

    #[test]
    fn stable_snapshot_requires_repeated_identical_reads_without_events() {
        let events = std::sync::atomic::AtomicU64::new(0);
        let mut reads = 0;
        let snapshot = stable_snapshot(&events, 0, || {
            reads += 1;
            Ok(valid_snapshot())
        })
        .unwrap();
        assert_eq!(reads, 2);
        assert!(resolve(&snapshot).is_ok());

        let events = std::sync::atomic::AtomicU64::new(0);
        let mut reads = 0;
        let result = stable_snapshot(&events, 0, || {
            reads += 1;
            if reads == 2 {
                events.fetch_add(1, Ordering::SeqCst);
            }
            Ok(valid_snapshot())
        });
        assert!(result.is_err());

        let events = std::sync::atomic::AtomicU64::new(0);
        let mut reads = 0;
        let result = stable_snapshot(&events, 0, || {
            reads += 1;
            let mut snapshot = valid_snapshot();
            if reads == 2 {
                snapshot.render.defaults[0] = Some(RENDER_VIRTUAL_ID.into());
            }
            Ok(snapshot)
        });
        assert!(result.is_err());
    }
}
