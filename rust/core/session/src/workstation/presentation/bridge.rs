//! Single-window worker media over a private OS-authenticated message pipe.
//! The control pipe transfers a one-use selection and a fresh pipe suffix.
//! Capture objects, executable paths and privileges stay in the worker.
//! The host owns the surface, audience, media keys and delivery checks.

mod applications;
pub use applications::{ApplicationLease, Applications};
mod fragments;
mod input;
mod leases;
pub(in crate::workstation) use leases::Leases;
#[cfg(test)]
mod tests;
mod worker;
pub use worker::Worker;

use super::{
    AttachmentId, PresentationId, Surface,
    feed::{Feed, InputTarget, Output, TargetObservation, WindowSource, video::Topology},
};
use crate::workstation::{
    game::audio,
    provider::{ProviderError, ProviderSession},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ProviderError>;

const VERSION: u8 = 1;
const MAX_CONTROL: usize = 1024;
const WAIT: Duration = Duration::from_secs(5);
const CAPTURE_MAX_AGE: Duration = Duration::from_secs(2);
const ENCODE_WAIT: Duration = Duration::from_secs(10);

fn require(value: bool) -> Result<()> {
    value.then_some(()).ok_or(ProviderError::Unavailable)
}

/// The native implementation uses one nonblocking, non-inheritable local
/// message pipe with verified peer PID, creation time, logon and ownership.
/// A zero-length message, disconnection or partial write must return Err.
pub trait Port {
    fn try_send(&mut self, data: &[u8]) -> Result<bool>;
    fn try_receive(&mut self) -> Result<Option<Vec<u8>>>;

    /// Pause between nonblocking attempts. A native pipe can supply a
    /// high-resolution wait without changing process-wide timer settings.
    fn wait_for_retry(&self, delay: Duration) {
        std::thread::sleep(delay);
    }
}

/// Check each worker pipe operation, including the first reply after a
/// blocked encode, every picture fragment and each send retry.
/// The callback observes notifications, never substitutes for the full
/// worker identity and endpoint checks on the control connection.
pub struct WatchedPort<P> {
    port: Option<P>,
    current: Box<dyn Fn() -> bool>,
}

impl<P: Port> WatchedPort<P> {
    pub fn new(port: P, current: impl Fn() -> bool + 'static) -> Result<Self> {
        require(current())?;
        Ok(Self {
            port: Some(port),
            current: Box::new(current),
        })
    }

    fn checked(&mut self) -> Result<&mut P> {
        if !(self.current)() {
            self.port = None;
        }
        self.port.as_mut().ok_or(ProviderError::Unavailable)
    }
}

impl<P: Port> Port for WatchedPort<P> {
    fn wait_for_retry(&self, delay: Duration) {
        if let Some(port) = &self.port {
            port.wait_for_retry(delay);
        }
    }

    fn try_send(&mut self, data: &[u8]) -> Result<bool> {
        self.checked()?.try_send(data)
    }

    fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
        let request = self.checked()?.try_receive()?;
        if request.is_some() {
            self.checked()?;
        }
        Ok(request)
    }
}

/// A pending selection must not follow the presentation through handoff
/// or reconnect. The limited worker sees only this digest, never the
/// controller's attachment token or device identity.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalScope([u8; 16]);

impl ApprovalScope {
    pub fn new(publisher: AttachmentId, presentation: PresentationId) -> Self {
        let hash = Sha256::new()
            .chain_update(b"Rubylight.Workstation.WindowApproval.v1\0")
            .chain_update(publisher.0.as_bytes())
            .chain_update(presentation.0.as_bytes())
            .finalize();
        let mut scope = [0; 16];
        scope.copy_from_slice(&hash[..16]);
        Self(scope)
    }

    pub(in crate::workstation) fn for_surface(surface: &Surface) -> Self {
        Self::new(surface.publisher.id, surface.presentation)
    }

    pub(in crate::workstation) fn valid(self) -> bool {
        self.0 != [0; 16]
    }
}

/// Minted when the limited worker pins a particular app window for one
/// controller. Knowing the ID alone cannot open a worker or join a feed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    application_id: Option<std::num::NonZeroU64>,
    generation: u64,
    scope: ApprovalScope,
    nonce: [u8; 16],
}

impl Selection {
    pub fn new(generation: u64, scope: ApprovalScope) -> Result<Self> {
        require(generation != 0 && scope.valid())?;
        Ok(Self {
            generation,
            scope,
            application_id: None,
            nonce: *Uuid::new_v4().as_bytes(),
        })
    }

    pub(in crate::workstation) fn for_application(mut self, id: std::num::NonZeroU64) -> Self {
        self.application_id = Some(id);
        self
    }

    pub(in crate::workstation) fn application_id(&self) -> Option<u64> {
        self.application_id.map(|id| id.get())
    }

    pub(in crate::workstation) fn matches(&self, generation: u64, scope: ApprovalScope) -> bool {
        self.generation == generation && self.scope == scope && self.nonce != [0; 16]
    }

    pub(in crate::workstation) fn accepts(&self, surface: &Surface) -> bool {
        self.matches(
            surface.provider.generation,
            ApprovalScope::for_surface(surface),
        )
    }
}

/// Keep the actual target and encoder settings inside the worker. A local
/// approval can be claimed once. Reopening or changing a window needs another.
pub struct Offers<T> {
    pending: std::collections::BTreeMap<Selection, (Instant, T)>,
}

impl<T> Default for Offers<T> {
    fn default() -> Self {
        Self {
            pending: std::collections::BTreeMap::new(),
        }
    }
}

impl<T> Offers<T> {
    pub fn offer(&mut self, generation: u64, scope: ApprovalScope, target: T) -> Result<Selection> {
        self.offer_for(generation, scope, None, target)
    }

    fn offer_for(
        &mut self,
        generation: u64,
        scope: ApprovalScope,
        application_id: Option<std::num::NonZeroU64>,
        target: T,
    ) -> Result<Selection> {
        let now = Instant::now();
        self.pending.retain(|_, (until, _)| now < *until);
        let mut id = Selection::new(generation, scope)?;
        if let Some(app) = application_id {
            id = id.for_application(app);
        }
        require(self.pending.len() < 16 && !self.pending.contains_key(&id))?;
        self.pending
            .insert(id, (now + Duration::from_secs(15), target));
        Ok(id)
    }

    pub fn claim(&mut self, id: Selection) -> Result<T> {
        let (until, target) = self.pending.remove(&id).ok_or(ProviderError::Unavailable)?;
        require(Instant::now() < until)?;
        Ok(target)
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

/// A pipe suffix is never a path. Derive a separate correlation key for
/// every generation, selection and pipe, including after a reconnect.
#[derive(Clone, Copy)]
pub struct Binding {
    selection: Selection,
    pipe: [u8; 16],
}

impl Binding {
    pub fn new(generation: u64, selection: Selection, pipe: [u8; 16]) -> Result<Self> {
        require(
            generation != 0
                && generation == selection.generation
                && selection.scope.valid()
                && selection.nonce != [0; 16]
                && pipe != [0; 16],
        )?;
        Ok(Self { selection, pipe })
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }
    pub fn pipe_id(&self) -> String {
        Uuid::from_bytes(self.pipe).hyphenated().to_string()
    }

    fn key(&self) -> [u8; 16] {
        let hash = Sha256::new()
            .chain_update(b"Rubylight.Workstation.Window.v1\0")
            .chain_update(self.selection.generation.to_le_bytes())
            .chain_update(self.selection.scope.0)
            .chain_update(
                self.selection
                    .application_id()
                    .unwrap_or_default()
                    .to_le_bytes(),
            )
            .chain_update(self.selection.nonce)
            .chain_update(self.pipe)
            .finalize();
        let mut key = [0; 16];
        key.copy_from_slice(&hash[..16]);
        key
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u8,
    key: [u8; 16],
    sequence: u64,
    body: T,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
enum Request {
    Describe {},
    GameAudio {
        image: u64,
        packet_ms: u8,
        high_quality: bool,
    },
    OpenInput {
        image: u64,
    },
    SendInput {
        stream: u64,
        image: u64,
        event: [u8; 16],
    },
    CheckInput {
        stream: u64,
    },
    CloseInput {
        stream: u64,
    },
    ObserveTarget {
        image: u64,
        target: InputTarget,
    },
    RefreshCapture {},
    Acquire {},
    Encode {
        image: u64,
        keyframe: bool,
        bitrate_kbps: u32,
    },
    Poll {
        image: u64,
    },
    WorkspaceDisplays {},
    Check {},
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "status", rename_all = "snake_case")]
enum Reply {
    GameAudio {
        image: u64,
        length: u16,
        age_ns: u64,
    },
    Format {
        rate_millihz: u32,
        bitrate_kbps: u32,
        full_chroma: bool,
        capture_lead_ns: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<super::feed::video::WindowFormat>,
    },
    InputOpened {
        stream: u64,
        supported: bool,
    },
    InputResult {
        stream: u64,
        delivered: bool,
    },
    InputStatus {
        stream: u64,
        active: bool,
    },
    InputClosed {
        stream: u64,
    },
    TargetObserved {
        image: u64,
        observation: TargetObservation,
    },
    Refreshed {},
    Idle {},
    Captured {
        age_ns: u64,
    },
    Pending {
        image: u64,
    },
    Picture {
        image: u64,
        length: u32,
        independent: bool,
    },
    WorkspaceDisplays {
        topology: String,
    },
    Checked {},
}

fn send(port: &mut impl Port, bytes: &[u8], deadline: Instant) -> Result<()> {
    loop {
        require(Instant::now() < deadline)?;
        if port.try_send(bytes)? {
            return Ok(());
        }
        port.wait_for_retry(Duration::from_micros(100));
    }
}

fn receive(port: &mut impl Port, deadline: Instant) -> Result<Vec<u8>> {
    loop {
        require(Instant::now() < deadline)?;
        if let Some(message) = port.try_receive()? {
            return Ok(message);
        }
        port.wait_for_retry(Duration::from_micros(100));
    }
}

fn encode<T: Serialize>(key: [u8; 16], sequence: u64, body: T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&Envelope {
        version: VERSION,
        key,
        sequence,
        body,
    })
    .map_err(|_| ProviderError::Unavailable)?;
    require(bytes.len() <= MAX_CONTROL)?;
    Ok(bytes)
}

fn decode<T: DeserializeOwned>(key: [u8; 16], sequence: u64, bytes: &[u8]) -> Result<T> {
    require(bytes.len() <= MAX_CONTROL)?;
    let value: Envelope<T> =
        serde_json::from_slice(bytes).map_err(|_| ProviderError::Unavailable)?;
    require(value.version == VERSION && value.key == key && value.sequence == sequence)?;
    Ok(value.body)
}

/// One complete access unit. The keyframe bit is taken from the encoder.
pub struct AccessUnit {
    pub bytes: Vec<u8>,
    pub idr: bool,
}

// Video and the optional input endpoint share one strictly ordered pipe.
// A missing acknowledgement closes it before another operation can run.
struct Remote<P> {
    exchange: Arc<Mutex<Option<Exchange<P>>>>,
    application: Option<u64>,
    capture_lead: Duration,
}

struct Exchange<P> {
    port: P,
    key: [u8; 16],
    sequence: u64,
    pending: Option<u64>,
    captured: Option<u64>,
    last_picture: Option<u64>,
}

impl<P: Port> Exchange<P> {
    fn game_audio(&mut self, format: audio::Format) -> Result<Option<audio::Packet>> {
        let image = self.last_picture.ok_or(ProviderError::Unavailable)?;
        let start = Instant::now();
        let deadline = start + audio::EXPIRY;
        let Reply::GameAudio {
            image: observed,
            length,
            age_ns,
        } = self.call(
            Request::GameAudio {
                image,
                packet_ms: format.packet_ms(),
                high_quality: format.high_quality(),
            },
            deadline,
        )?
        else {
            return Err(ProviderError::Unavailable);
        };
        require(image == observed && Instant::now() < deadline)?;
        if length == 0 {
            require(age_ns == 0)?;
            return Ok(None);
        }
        let length = usize::from(length);
        require((2..=audio::MAX_BYTES).contains(&length))?;
        // Charge the full round trip to the sample. The worker's monotonic
        // clock need not have the same origin as the host's.
        let captured = start
            .checked_sub(Duration::from_nanos(age_ns))
            .ok_or(ProviderError::Unavailable)?;
        let bytes = fragments::receive(self.key, self.sequence, length, || {
            receive(&mut self.port, deadline)
        })?;
        format.packet(captured, bytes).map(Some)
    }

    fn call(&mut self, request: Request, deadline: Instant) -> Result<Reply> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ProviderError::Unavailable)?;
        send(
            &mut self.port,
            &encode(self.key, self.sequence, request)?,
            deadline,
        )?;
        let bytes = receive(&mut self.port, deadline)?;
        decode(self.key, self.sequence, &bytes)
    }

    fn output(&mut self, request: Request, expected: u64) -> Result<Output<AccessUnit>> {
        let deadline = Instant::now() + ENCODE_WAIT;
        match self.call(request, deadline)? {
            Reply::Pending { image } if image == expected => {
                self.pending = Some(image);
                Ok(Output::Pending)
            }
            Reply::Picture {
                image,
                length,
                independent,
            } if image == expected => {
                let bytes = fragments::receive(self.key, self.sequence, length as usize, || {
                    receive(&mut self.port, deadline)
                })?;
                require(Instant::now() < deadline)?;
                self.pending = None;
                self.last_picture = Some(image);
                Ok(Output::Whole {
                    data: AccessUnit {
                        bytes,
                        idr: independent,
                    },
                    independent,
                })
            }
            _ => Err(ProviderError::Unavailable),
        }
    }

    fn observe_target(&mut self, target: InputTarget) -> Result<TargetObservation> {
        let image = self.last_picture.ok_or(ProviderError::Unavailable)?;
        match self.call(
            Request::ObserveTarget { image, target },
            Instant::now() + WAIT,
        )? {
            Reply::TargetObserved {
                image: echoed,
                observation,
            } if image == echoed => Ok(observation),
            _ => Err(ProviderError::Unavailable),
        }
    }

    fn recheck(&mut self) -> Result<()> {
        require(matches!(
            self.call(Request::Check {}, Instant::now() + WAIT)?,
            Reply::Checked {}
        ))
    }

    fn acquire(&mut self) -> Result<Option<(Instant, u64)>> {
        require(self.pending.is_none())?;
        self.captured = None;
        let sent = Instant::now();
        match self.call(Request::Acquire {}, sent + WAIT)? {
            Reply::Idle {} => Ok(None),
            Reply::Captured { age_ns } => {
                // Instant has no cross-process representation. The capture
                // predates the worker observation by exactly age_ns. The
                // request start is a conservative lower bound on that
                // observation, so even a delayed reply cannot cross a join.
                let stamp = sent
                    .checked_sub(Duration::from_nanos(age_ns))
                    .ok_or(ProviderError::Unavailable)?;
                // A receiver can close its input endpoint between capture
                // and encode. Keep the image ID independent of that message.
                self.captured = Some(self.sequence);
                Ok(Some((stamp, self.sequence)))
            }
            _ => Err(ProviderError::Unavailable),
        }
    }

    fn encode(
        &mut self,
        image: u64,
        keyframe: bool,
        bitrate_kbps: u32,
    ) -> Result<Output<AccessUnit>> {
        require(self.pending.is_none() && Some(image) == self.captured.take())?;
        self.output(
            Request::Encode {
                image,
                keyframe,
                bitrate_kbps,
            },
            image,
        )
    }

    fn poll(&mut self) -> Result<Output<AccessUnit>> {
        let image = self.pending.ok_or(ProviderError::Unavailable)?;
        self.output(Request::Poll { image }, image)
    }
}

fn decode_topology(value: &str) -> Result<Topology> {
    require(
        value.len() <= Topology::MAX_BYTES * 2
            && !value.as_bytes().iter().any(u8::is_ascii_uppercase),
    )?;
    let bytes = hex::decode(value).map_err(|_| ProviderError::Unavailable)?;
    Topology::decode(&bytes).ok_or(ProviderError::Unavailable)
}

impl<P: Port + Send + 'static> WindowSource for Remote<P> {
    type Image = u64;
    type Encoded = AccessUnit;

    fn application_id(&self) -> Option<u64> {
        self.application
    }

    fn capture_lead(&self) -> Duration {
        self.capture_lead
    }

    fn game_audio(&mut self, format: audio::Format) -> Result<Option<audio::Packet>> {
        require(self.application.is_some())?;
        exchange(&self.exchange, |worker| worker.game_audio(format))
    }

    fn workspace_displays(&mut self) -> Result<Topology> {
        require(self.application.is_some())?;
        exchange(&self.exchange, |worker| {
            match worker.call(Request::WorkspaceDisplays {}, Instant::now() + WAIT)? {
                Reply::WorkspaceDisplays { topology } => decode_topology(&topology),
                _ => Err(ProviderError::Unavailable),
            }
        })
    }

    fn open_input(&mut self) -> Result<Option<Box<dyn super::feed::input::Endpoint>>> {
        input::open(&self.exchange)
    }

    fn observe_target(&mut self, target: InputTarget) -> Result<TargetObservation> {
        exchange(&self.exchange, |worker| worker.observe_target(target))
    }

    fn recheck(&mut self) -> Result<()> {
        exchange(&self.exchange, Exchange::recheck)
    }

    fn refresh_capture(&mut self) -> Result<()> {
        exchange(&self.exchange, |worker| {
            require(worker.pending.is_none())?;
            worker.captured = None;
            require(matches!(
                worker.call(Request::RefreshCapture {}, Instant::now() + WAIT)?,
                Reply::Refreshed {}
            ))
        })
    }

    fn acquire(&mut self) -> Result<Option<(Instant, u64)>> {
        exchange(&self.exchange, Exchange::acquire)
    }

    fn encode(
        &mut self,
        image: u64,
        keyframe: bool,
        bitrate_kbps: u32,
    ) -> Result<Output<AccessUnit>> {
        exchange(&self.exchange, |worker| {
            worker.encode(image, keyframe, bitrate_kbps)
        })
    }

    fn poll(&mut self) -> Result<Output<AccessUnit>> {
        exchange(&self.exchange, Exchange::poll)
    }

    // The worker brackets the actual capture, encode and poll work with full
    // source checks inside the same authenticated request. A separate Check
    // RPC here would only duplicate those within-operation checks.
    fn acquire_checked(&mut self) -> Result<Option<(Instant, u64)>> {
        exchange(&self.exchange, Exchange::acquire)
    }

    fn encode_checked(
        &mut self,
        image: u64,
        keyframe: bool,
        bitrate_kbps: u32,
    ) -> Result<Output<AccessUnit>> {
        exchange(&self.exchange, |worker| {
            worker.encode(image, keyframe, bitrate_kbps)
        })
    }

    fn poll_checked(&mut self) -> Result<Output<AccessUnit>> {
        exchange(&self.exchange, Exchange::poll)
    }
}

fn exchange<P, T>(
    shared: &Mutex<Option<Exchange<P>>>,
    run: impl FnOnce(&mut Exchange<P>) -> Result<T>,
) -> Result<T> {
    let mut slot = shared.lock().map_err(|_| ProviderError::Unavailable)?;
    let result = run(slot.as_mut().ok_or(ProviderError::Unavailable)?);
    if result.is_err() {
        *slot = None;
    }
    result
}

/// Completes the host half only for the same verified worker and scope.
/// The private source cannot be extracted and used by another coordinator.
pub(in crate::workstation) fn connect<P: Port + Send + 'static>(
    leases: &mut Leases,
    port: P,
    binding: Binding,
    worker: &ProviderSession,
    surface: Surface,
) -> Result<Feed<impl WindowSource<Encoded = AccessUnit> + use<P>>> {
    require(surface.provider == *worker && binding.selection.accepts(&surface))?;
    let mut exchange = Exchange {
        port: leases.insert(&surface, binding.selection.application_id(), port)?,
        key: binding.key(),
        sequence: 0,
        pending: None,
        captured: None,
        last_picture: None,
    };
    let Reply::Format {
        rate_millihz,
        bitrate_kbps,
        full_chroma,
        capture_lead_ns,
        window,
    } = exchange.call(Request::Describe {}, Instant::now() + WAIT)?
    else {
        return Err(ProviderError::Unavailable);
    };
    let format = super::feed::StreamFormat::new(rate_millihz, bitrate_kbps, full_chroma)?;
    let format = match window {
        Some(description) => format.with_window(description)?,
        None => format,
    };
    let capture_lead = Duration::from_nanos(capture_lead_ns);
    require(capture_lead < CAPTURE_MAX_AGE)?;
    let mut source = Remote {
        exchange: Arc::new(Mutex::new(Some(exchange))),
        application: binding.selection.application_id(),
        capture_lead,
    };
    source.recheck()?;
    Ok(Feed::paced(surface, source, format))
}
