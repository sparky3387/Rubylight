//! Portable multi-window presentation controller for a negotiated Work session
//! (`docs/designs/32-workstation-mode.md`).
//!
//! The controller composes the pure [`WorkSession`] reducer with bounded surface
//! snapshots, per-surface frame acceptance, modal focus routing, viewport/DPI
//! mapping and a bounded local input/action queue. It has no wire format, OS
//! shell, capability invention or fallback path: every decision is a value in,
//! value out and the host remains the authority for grants and lifecycle.

mod input;
mod layout;
mod video;
pub use input::{BoundSurface, DispatchError, InputBinding, InputBindingError};
pub(super) use video::VideoState;
pub use video::{VideoBinding, VideoReservation};

use super::{
    AttachBegin, AttachmentAccepted, AttachmentResponse, DisconnectOutcome, Effects, FrameStamp,
    InputId, LossReason, Phase, Refusal, Scope, WorkOffer, WorkSession,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Upper bound on surfaces in one validated snapshot.
pub const MAX_SURFACES: usize = 32;
/// Host surface dimension and scale bounds, matching the shared workspace model.
pub const MAX_SURFACE_DIMENSION: u32 = 16_384;
pub const MIN_SCALE_PCT: u16 = 50;
pub const MAX_SCALE_PCT: u16 = 500;

/// Opaque host per-window identifier. It never carries a raw handle or title.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(u64);

impl WindowId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Host incarnation of a window identifier. Reusing a numeric ID creates a
/// different identity and cannot inherit old frames, input or held state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Incarnation(u64);

impl Incarnation {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Full opaque identity of one host surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceKey {
    pub window: WindowId,
    pub incarnation: Incarnation,
}

impl SurfaceKey {
    pub const fn new(window: WindowId, incarnation: Incarnation) -> Self {
        Self {
            window,
            incarnation,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceKind {
    Monitor,
    Application,
    Dialog,
}

/// Host virtual-desktop rectangle in physical pixels. Negative origins are valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// One host-published monitor, application or child dialog surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    pub key: SurfaceKey,
    pub kind: SurfaceKind,
    /// Dialog owner; required only for [`SurfaceKind::Dialog`].
    pub parent: Option<SurfaceKey>,
    /// Modal dialogs route focus and block their owner tree.
    pub modal: bool,
    pub bounds: Rect,
    /// Host DPI scale in percent (`100` is 96 DPI).
    pub scale_pct: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    Move,
    Down(u16),
    Up(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    Resize { width: u32, height: u32 },
    Minimize,
    Close,
    RequestFocus,
}

/// One input/action event queued under a real [`WorkSession`] input token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedEvent {
    Pointer {
        surface: SurfaceKey,
        point: SurfacePoint,
        action: PointerAction,
    },
    Key {
        surface: SurfaceKey,
        code: u32,
        down: bool,
    },
    Action {
        surface: SurfaceKey,
        action: WindowAction,
    },
}

impl QueuedEvent {
    pub const fn surface(self) -> SurfaceKey {
        match self {
            Self::Pointer { surface, .. }
            | Self::Key { surface, .. }
            | Self::Action { surface, .. } => surface,
        }
    }
}

/// Locally held input that must be released on focus loss or emergency release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HeldInput {
    Key { surface: SurfaceKey, code: u32 },
    PointerButton { surface: SurfaceKey, button: u16 },
}

impl HeldInput {
    pub const fn surface(self) -> SurfaceKey {
        match self {
            Self::Key { surface, .. } | Self::PointerButton { surface, .. } => surface,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceFrame {
    pub stamp: FrameStamp,
    /// Snapshot used when capturing this frame. Independent of the per-window sequence.
    pub snapshot_revision: u64,
    pub surface: SurfaceKey,
    pub revision: u64,
}

/// A host snapshot of all workstation surfaces, atomically validated before use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceSnapshot {
    pub stamp: FrameStamp,
    pub revision: u64,
    pub surfaces: Vec<Surface>,
    /// Host focus hint; routed through modal dialogs before presentation.
    pub focused: Option<SurfaceKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceError {
    Empty,
    TooMany,
    InvalidRevision,
    ZeroIdentity,
    DuplicateWindow,
    InvalidGeometry,
    InvalidScale,
    InvalidKind,
    MissingParent,
    ParentNotContainer,
    ParentCycle,
    UnknownSurface,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Refused(Refusal),
    InvalidSnapshot(SurfaceError),
    StaleSnapshot,
    UnknownSurface,
    NotPresented,
    BlackBar,
    InvalidView,
    InvalidAction,
    ModalBlocked,
}

impl From<Refusal> for Error {
    fn from(value: Refusal) -> Self {
        Self::Refused(value)
    }
}

impl From<SurfaceError> for Error {
    fn from(value: SurfaceError) -> Self {
        Self::InvalidSnapshot(value)
    }
}

/// Client viewport dimensions in logical points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewLayout {
    pub content_x: f32,
    pub content_y: f32,
    pub content_width: f32,
    pub content_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bars {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl ViewLayout {
    pub fn bars(self, view: ViewSize) -> Bars {
        Bars {
            left: self.content_x,
            top: self.content_y,
            right: (view.width as f32 - self.content_x - self.content_width).max(0.0),
            bottom: (view.height as f32 - self.content_y - self.content_height).max(0.0),
        }
    }
}

/// Surface-local coordinate; physical pixels and 96-DPI logical coordinates are both exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfacePoint {
    pub physical_x: i32,
    pub physical_y: i32,
    pub logical_x: i32,
    pub logical_y: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseReport {
    pub released: Vec<HeldInput>,
    pub dropped_events: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusChange {
    pub previous: Option<SurfaceKey>,
    pub current: Option<SurfaceKey>,
    pub release: ReleaseReport,
}

impl SurfaceSnapshot {
    /// Validate bounds, identity uniqueness, kinds, parent links, acyclicity and focus in one pass.
    pub fn validate(&self) -> Result<(), SurfaceError> {
        if self.revision == 0 {
            return Err(SurfaceError::InvalidRevision);
        }
        // Closing the final app publishes a blank selection. Its revision
        // still fences delayed frames, snapshots and input for that app.
        if self.surfaces.is_empty() && self.focused.is_some() {
            return Err(SurfaceError::Empty);
        }
        if self.surfaces.len() > MAX_SURFACES {
            return Err(SurfaceError::TooMany);
        }
        let mut by_key = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for surface in &self.surfaces {
            if surface.key.window.raw() == 0 || surface.key.incarnation.raw() == 0 {
                return Err(SurfaceError::ZeroIdentity);
            }
            if !ids.insert(surface.key.window) || by_key.insert(surface.key, surface).is_some() {
                return Err(SurfaceError::DuplicateWindow);
            }
            let b = surface.bounds;
            if b.width == 0
                || b.height == 0
                || b.width > MAX_SURFACE_DIMENSION
                || b.height > MAX_SURFACE_DIMENSION
                || i64::from(b.x) + i64::from(b.width) > i64::from(i32::MAX)
                || i64::from(b.y) + i64::from(b.height) > i64::from(i32::MAX)
            {
                return Err(SurfaceError::InvalidGeometry);
            }
            if !(MIN_SCALE_PCT..=MAX_SCALE_PCT).contains(&surface.scale_pct) {
                return Err(SurfaceError::InvalidScale);
            }
            match surface.kind {
                SurfaceKind::Monitor | SurfaceKind::Application => {
                    if surface.parent.is_some() || surface.modal {
                        return Err(SurfaceError::InvalidKind);
                    }
                }
                SurfaceKind::Dialog => {
                    if surface.parent.is_none() {
                        return Err(SurfaceError::MissingParent);
                    }
                }
            }
        }
        for surface in &self.surfaces {
            if let Some(parent_key) = surface.parent {
                let Some(parent) = by_key.get(&parent_key) else {
                    return Err(SurfaceError::MissingParent);
                };
                if surface.kind != SurfaceKind::Dialog || parent.kind == SurfaceKind::Monitor {
                    return Err(SurfaceError::ParentNotContainer);
                }
            }
        }
        for surface in &self.surfaces {
            let mut seen = BTreeSet::new();
            let mut current = Some(surface.key);
            while let Some(key) = current {
                if !seen.insert(key) {
                    return Err(SurfaceError::ParentCycle);
                }
                current = by_key.get(&key).and_then(|item| item.parent);
            }
        }
        if let Some(focused) = self.focused
            && !by_key.contains_key(&focused)
        {
            return Err(SurfaceError::UnknownSurface);
        }
        Ok(())
    }

    fn parent(&self, key: SurfaceKey) -> Option<SurfaceKey> {
        self.surfaces
            .iter()
            .find(|surface| surface.key == key)
            .and_then(|surface| surface.parent)
    }

    fn root(&self, mut key: SurfaceKey) -> SurfaceKey {
        for _ in 0..=self.surfaces.len() {
            match self.parent(key) {
                Some(parent) => key = parent,
                None => break,
            }
        }
        key
    }

    fn depth(&self, mut key: SurfaceKey) -> usize {
        let mut depth = 0;
        for _ in 0..=self.surfaces.len() {
            match self.parent(key) {
                Some(parent) => {
                    key = parent;
                    depth += 1;
                }
                None => break,
            }
        }
        depth
    }

    fn is_ancestor(&self, ancestor: SurfaceKey, mut key: SurfaceKey) -> bool {
        for _ in 0..=self.surfaces.len() {
            if key == ancestor {
                return true;
            }
            match self.parent(key) {
                Some(parent) => key = parent,
                None => return false,
            }
        }
        false
    }

    /// Route `target` to the deepest modal dialog in its owner tree that blocks it.
    pub fn route_focus(&self, target: SurfaceKey) -> Result<SurfaceKey, SurfaceError> {
        if !self.surfaces.iter().any(|surface| surface.key == target) {
            return Err(SurfaceError::UnknownSurface);
        }
        let root = self.root(target);
        let mut best: Option<(usize, SurfaceKey)> = None;
        for surface in &self.surfaces {
            if surface.kind != SurfaceKind::Dialog
                || !surface.modal
                || self.root(surface.key) != root
            {
                continue;
            }
            let depth = self.depth(surface.key);
            if best.is_none_or(|(old_depth, old_key)| {
                depth > old_depth || (depth == old_depth && surface.key < old_key)
            }) {
                best = Some((depth, surface.key));
            }
        }
        // The deepest modal blocks every other branch, including sibling
        // modals. A child of that dialog can still take focus.
        Ok(best.map_or(target, |(_, key)| {
            if self.is_ancestor(key, target) {
                target
            } else {
                key
            }
        }))
    }
}

impl Surface {
    fn invalid_geometry(&self) -> bool {
        self.bounds.width == 0
            || self.bounds.height == 0
            || self.bounds.width > MAX_SURFACE_DIMENSION
            || self.bounds.height > MAX_SURFACE_DIMENSION
            || !(MIN_SCALE_PCT..=MAX_SCALE_PCT).contains(&self.scale_pct)
    }

    /// Fit the surface into a client view preserving aspect ratio; bars are black bars.
    pub fn fit_in(&self, view: ViewSize) -> Result<ViewLayout, Error> {
        if view.width == 0 || view.height == 0 {
            return Err(Error::InvalidView);
        }
        if self.invalid_geometry() {
            return Err(Error::InvalidSnapshot(SurfaceError::InvalidGeometry));
        }
        let vw = view.width as f32;
        let vh = view.height as f32;
        let sw = self.bounds.width as f32;
        let sh = self.bounds.height as f32;
        let scale = (vw / sw).min(vh / sh);
        let content_width = sw * scale;
        let content_height = sh * scale;
        Ok(ViewLayout {
            content_x: (vw - content_width) / 2.0,
            content_y: (vh - content_height) / 2.0,
            content_width,
            content_height,
        })
    }

    /// Map a client view point to host surface-local coordinates, returning `Ok(None)` in bars.
    pub fn map_pointer(
        &self,
        view: ViewSize,
        x: f32,
        y: f32,
    ) -> Result<Option<SurfacePoint>, Error> {
        let layout = self.fit_in(view)?;
        let right = layout.content_x + layout.content_width;
        let bottom = layout.content_y + layout.content_height;
        if !(x >= layout.content_x && x < right && y >= layout.content_y && y < bottom) {
            return Ok(None);
        }
        let nx = ((x - layout.content_x) / layout.content_width).clamp(0.0, 1.0);
        let ny = ((y - layout.content_y) / layout.content_height).clamp(0.0, 1.0);
        let physical_x =
            ((nx * self.bounds.width as f32) as i64).min(i64::from(self.bounds.width) - 1) as i32;
        let physical_y =
            ((ny * self.bounds.height as f32) as i64).min(i64::from(self.bounds.height) - 1) as i32;
        let dip = |px: i32| -> i32 {
            ((i64::from(px) * 100 + i64::from(self.scale_pct) / 2) / i64::from(self.scale_pct))
                as i32
        };
        Ok(Some(SurfacePoint {
            physical_x,
            physical_y,
            logical_x: dip(physical_x),
            logical_y: dip(physical_y),
        }))
    }
}

#[derive(Clone, Copy, Debug)]
struct PresentedSurface {
    stamp: FrameStamp,
    revision: u64,
}

/// Multi-window presentation controller over one real [`WorkSession`].
#[derive(Debug)]
pub struct WindowController {
    session: WorkSession,
    snapshot: Option<SurfaceSnapshot>,
    revision_floor: u64,
    frames: BTreeMap<SurfaceKey, PresentedSurface>,
    focused: Option<SurfaceKey>,
    queued: BTreeMap<InputId, QueuedEvent>,
    // Buttons keep their last in-bounds point for capture release. Keys have no point.
    held: BTreeMap<HeldInput, Option<SurfacePoint>>,
    input: Option<Arc<input::InputConsent>>,
}

impl Default for WindowController {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowController {
    pub fn new() -> Self {
        Self {
            session: WorkSession::new(),
            snapshot: None,
            revision_floor: 0,
            frames: BTreeMap::new(),
            focused: None,
            queued: BTreeMap::new(),
            held: BTreeMap::new(),
            input: None,
        }
    }

    pub fn session(&self) -> &WorkSession {
        &self.session
    }

    pub fn begin_audio(
        &mut self,
        stamp: FrameStamp,
        direction: super::AudioDirection,
    ) -> Result<super::AudioBinding, Refusal> {
        self.session.begin_audio(stamp, direction)
    }

    pub fn stop_audio(&mut self, direction: super::AudioDirection) {
        self.session.stop_audio(direction);
    }

    pub fn begin_clipboard(
        &mut self,
        stamp: FrameStamp,
    ) -> Result<super::ClipboardBinding, Refusal> {
        self.session.begin_clipboard(stamp)
    }

    pub fn stop_files(&mut self) {
        self.session.stop_files();
    }

    pub fn stop_clipboard(&mut self) {
        self.session.stop_clipboard();
    }

    pub fn begin_webauthn(&mut self, stamp: FrameStamp) -> Result<super::WebAuthnBinding, Refusal> {
        self.session.begin_webauthn(stamp)
    }

    pub fn stop_webauthn(&mut self) {
        self.session.stop_webauthn();
    }

    pub fn workspace_controls(&mut self) -> super::panel::Controls<'_> {
        super::panel::Controls(&mut self.session)
    }

    pub fn snapshot(&self) -> Option<&SurfaceSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn focused(&self) -> Option<SurfaceKey> {
        self.focused
    }

    pub fn queued_len(&self) -> usize {
        self.queued.len()
    }

    pub fn held_inputs(&self) -> Vec<HeldInput> {
        self.held.keys().copied().collect()
    }

    pub fn may_fallback_to_desktop(&self) -> bool {
        self.session.may_fallback_to_desktop()
    }

    // WorkSession lifecycle is wrapped so local presentation and queued input are torn down with
    // the same transitions as the shared reducer.
    pub fn negotiate(&mut self, offer: WorkOffer) -> Effects {
        let effects = self.session.negotiate(offer);
        if offer != WorkOffer::Compatible || self.session.phase() != Phase::Attached {
            self.clear_local();
        }
        effects
    }

    pub fn begin_attach(&mut self, scope: Scope) -> Result<AttachBegin, Refusal> {
        let begin = self.session.begin_attach(scope)?;
        self.clear_local();
        Ok(begin)
    }

    pub fn receive_attachment(
        &mut self,
        response: AttachmentResponse,
    ) -> Result<AttachmentAccepted, Refusal> {
        let accepted = self.session.receive_attachment(response);
        if accepted.is_ok() || self.session.phase() != Phase::Attached {
            self.clear_local();
        }
        accepted
    }

    pub fn handoff(
        &mut self,
        generation: u64,
        selection_revision: u64,
    ) -> Result<Effects, Refusal> {
        let effects = self.session.handoff(generation, selection_revision)?;
        self.clear_local();
        Ok(effects)
    }

    pub fn lose(&mut self, reason: LossReason) -> Effects {
        let effects = self.session.lose(reason);
        self.clear_local();
        effects
    }

    /// Consume a close notification only for this exact control connection.
    pub fn controller_lost(&mut self, connection: &std::sync::Weak<()>) -> Effects {
        let effects = self.session.controller_lost(connection);
        if !effects.is_empty() {
            self.clear_local();
        }
        effects
    }

    pub fn connection_lost(&mut self) -> Effects {
        let effects = self.session.connection_lost();
        if !effects.is_empty() || self.session.phase() != Phase::Attached {
            self.clear_local();
        }
        effects
    }

    pub fn disconnect(&mut self) -> DisconnectOutcome {
        let outcome = self.session.disconnect();
        self.clear_local();
        outcome
    }

    pub fn host_ended(&mut self) -> Effects {
        let effects = self.session.host_ended();
        self.clear_local();
        effects
    }

    fn active_stamp(&self) -> Option<FrameStamp> {
        if self.session.phase() != Phase::Attached
            || self.session.transport_lost()
            || self.session.video.is_orphaned()
        {
            return None;
        }
        let scope = self.session.scope()?;
        Some(FrameStamp {
            generation: self.session.generation()?,
            selection_revision: self.session.selection_revision(),
            presentation: scope.presentation,
        })
    }

    fn clear_local(&mut self) {
        self.snapshot = None;
        self.revision_floor = 0;
        self.frames.clear();
        self.focused = None;
        self.queued.clear();
        self.held.clear();
        self.input = None;
        self.session.video.clear_all();
    }

    fn discard_queued(&mut self) -> usize {
        let ids: Vec<InputId> = self.queued.keys().copied().collect();
        self.queued.clear();
        for id in &ids {
            // Consume valid WorkSession tokens without delivering their payload. On teardown
            // transitions the reducer has already cleared its queue, so errors are ignored.
            let _ = self.session.dispatch_input(*id);
        }
        ids.len()
    }

    fn surface(&self, key: SurfaceKey) -> Result<&Surface, Error> {
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or(Error::Refused(Refusal::NotAttached))?;
        snapshot
            .surfaces
            .iter()
            .find(|surface| surface.key == key)
            .ok_or(Error::UnknownSurface)
    }

    fn ensure_owner(&self) -> Result<(), Error> {
        match self.session.phase() {
            Phase::Attached => match self.session.scope() {
                Some(scope) if scope.owns_input() => Ok(()),
                Some(_) => Err(Error::Refused(Refusal::NotOwner)),
                None => Err(Error::Refused(Refusal::NotAttached)),
            },
            Phase::Dormant => Err(Error::Refused(Refusal::Dormant)),
            Phase::Blocked => Err(Error::Refused(Refusal::Blocked)),
            Phase::Ended => Err(Error::Refused(Refusal::Ended)),
            Phase::Negotiated | Phase::Attaching | Phase::Detached => {
                Err(Error::Refused(Refusal::NotAttached))
            }
        }
    }

    fn check_media_scope(&self, stamp: FrameStamp) -> Result<Scope, Error> {
        match self.session.phase() {
            Phase::Attached => self.session.media_scope(stamp).map_err(Error::Refused),
            Phase::Dormant => Err(Error::Refused(Refusal::Dormant)),
            Phase::Blocked => Err(Error::Refused(Refusal::Blocked)),
            Phase::Ended => Err(Error::Refused(Refusal::Ended)),
            Phase::Negotiated | Phase::Attaching | Phase::Detached => {
                Err(Error::Refused(Refusal::NotAttached))
            }
        }
    }

    fn require_surface_presented(&self, key: SurfaceKey) -> Result<(), Error> {
        if self.session.phase() != Phase::Attached {
            return Err(Error::Refused(Refusal::NotAttached));
        }
        self.surface(key)?;
        if self.session.video.is_orphaned() {
            return Err(Error::NotPresented);
        }
        let snapshot = self.snapshot.as_ref().ok_or(Error::NotPresented)?;
        if snapshot.route_focus(key)? != key {
            return Err(Error::ModalBlocked);
        }
        let active = self
            .active_stamp()
            .ok_or(Error::Refused(Refusal::NotAttached))?;
        let frame = self.frames.get(&key).ok_or(Error::NotPresented)?;
        if frame.stamp != active {
            return Err(Error::NotPresented);
        }
        Ok(())
    }

    /// Validate and atomically apply a bounded surface snapshot to the active attachment.
    /// The platform must release the returned held inputs on the old surface.
    pub fn apply_snapshot(&mut self, snapshot: SurfaceSnapshot) -> Result<ReleaseReport, Error> {
        snapshot.validate().map_err(Error::InvalidSnapshot)?;
        if snapshot.revision <= self.revision_floor {
            return Err(Error::StaleSnapshot);
        }
        let new_focus = match snapshot.focused {
            Some(target) => Some(
                snapshot
                    .route_focus(target)
                    .map_err(Error::InvalidSnapshot)?,
            ),
            None => None,
        };
        let replacing_video = self.session.video.has_active_or_orphaned();
        let mut invalidated = BTreeSet::new();
        if let Some(old) = &self.snapshot {
            for old_surface in &old.surfaces {
                let unchanged = !replacing_video
                    && snapshot
                        .surfaces
                        .iter()
                        .find(|surface| surface.key == old_surface.key)
                        == Some(old_surface);
                // A modal can open or disappear without changing its parent's
                // geometry. Pixels from behind it cannot authorize a click on
                // the newly exposed window. Keep unrelated windows interactive.
                let key = old_surface.key;
                if !unchanged
                    || old.route_focus(key) != snapshot.route_focus(key)
                    || (new_focus == Some(key)
                        && (new_focus != self.focused || old.focused != snapshot.focused))
                {
                    invalidated.insert(old_surface.key);
                }
            }
        }
        // Layout metadata is not evidence that a decoder presented any pixels.
        self.session
            .media_scope(snapshot.stamp)
            .map_err(Error::Refused)?;
        let mut release = ReleaseReport::default();
        let new_keys: BTreeSet<SurfaceKey> = snapshot
            .surfaces
            .iter()
            .map(|surface| surface.key)
            .collect();
        self.frames.retain(|key, _| {
            !replacing_video && new_keys.contains(key) && !invalidated.contains(key)
        });
        if let Some(catalog) = &mut self.session.catalog {
            // App and display mapping belongs to the old snapshot, even
            // when some unchanged surfaces continue displaying pixels.
            catalog.panel.retire_scene();
        }
        if self.frames.is_empty() {
            self.session.presented = None;
            self.session.stop_clipboard();
            self.session.audio.clear();
            self.session.stop_webauthn();
        }
        if replacing_video || new_focus != self.focused {
            release = self.emergency_release();
        } else {
            let stale: Vec<InputId> = self
                .queued
                .iter()
                .filter_map(|(id, event)| {
                    let target = event.surface();
                    (invalidated.contains(&target)
                        || !new_keys.contains(&target)
                        || snapshot.route_focus(target) != Ok(target))
                    .then_some(*id)
                })
                .collect();
            release.dropped_events = stale.len();
            for id in stale {
                self.queued.remove(&id);
                let _ = self.session.dispatch_input(id);
            }
            self.held.retain(|held, _| {
                let key = held.surface();
                let keep = new_keys.contains(&key)
                    && !invalidated.contains(&key)
                    && snapshot.route_focus(key) == Ok(key);
                if !keep {
                    release.released.push(*held);
                }
                keep
            });
        }
        if self.input.as_ref().is_some_and(|active| {
            new_focus != Some(active.surface)
                || !new_keys.contains(&active.surface)
                || invalidated.contains(&active.surface)
                || snapshot.route_focus(active.surface) != Ok(active.surface)
                || !self.frames.contains_key(&active.surface)
        }) {
            self.input = None;
        }
        if replacing_video {
            self.session.stop_files();
            self.session.video.retire_active();
        }
        self.session.video.retire_stale_pending(snapshot.revision);
        self.revision_floor = snapshot.revision;
        self.focused = new_focus;
        self.snapshot = Some(snapshot);
        Ok(release)
    }

    fn check_surface_frame_target(&self, frame: SurfaceFrame) -> Result<(), Error> {
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or(Error::Refused(Refusal::NotAttached))?;
        if self.session.video.is_orphaned() {
            return Err(Error::Refused(Refusal::StaleFrame));
        }
        self.surface(frame.surface)?;
        if frame.snapshot_revision != snapshot.revision
            || frame.revision == 0
            || self
                .frames
                .get(&frame.surface)
                .is_some_and(|old| frame.revision <= old.revision)
        {
            return Err(Error::Refused(Refusal::StaleFrame));
        }
        Ok(())
    }

    fn validate_surface_frame(&self, frame: SurfaceFrame) -> Result<(), Error> {
        self.check_surface_frame_target(frame)?;
        self.session
            .media_scope(frame.stamp)
            .map_err(Error::Refused)?;
        Ok(())
    }

    /// Accept one surface frame only when its stamp, surface identity and revision are current.
    pub fn accept_surface_frame(&mut self, frame: SurfaceFrame) -> Result<(), Error> {
        if self.session.video.has_active_or_orphaned() {
            return Err(Error::Refused(Refusal::StaleFrame));
        }
        self.commit_surface_frame(frame)
    }

    fn commit_surface_frame(&mut self, frame: SurfaceFrame) -> Result<(), Error> {
        self.check_surface_frame_target(frame)?;
        self.session
            .accept_frame(frame.stamp)
            .map_err(Error::Refused)?;
        self.frames.insert(
            frame.surface,
            PresentedSurface {
                stamp: frame.stamp,
                revision: frame.revision,
            },
        );
        Ok(())
    }

    /// Map a client view coordinate into the current snapshot's surface, rejecting bars.
    pub fn map_pointer(
        &self,
        surface: SurfaceKey,
        view: ViewSize,
        x: f32,
        y: f32,
    ) -> Result<Option<SurfacePoint>, Error> {
        self.surface(surface)?.map_pointer(view, x, y)
    }

    fn queue_event(&mut self, event: QueuedEvent) -> Result<InputId, Error> {
        let id = self.session.queue_input().map_err(Error::Refused)?;
        self.queued.insert(id, event);
        Ok(id)
    }

    // Account for a press, drag or release still waiting for dispatch when
    // the platform reports the next event for this button.
    fn capture(&self, button: u16) -> Option<(SurfaceKey, SurfacePoint)> {
        let mut captured = self.held.iter().find_map(|(held, point)| match *held {
            HeldInput::PointerButton { surface, button: b } if b == button => {
                point.map(|p| (surface, p))
            }
            _ => None,
        });
        for event in self.queued.values() {
            if let QueuedEvent::Pointer {
                surface,
                point,
                action,
            } = *event
            {
                match action {
                    PointerAction::Down(b) if b == button => captured = Some((surface, point)),
                    PointerAction::Move if captured.is_some_and(|(key, _)| key == surface) => {
                        captured = Some((surface, point));
                    }
                    PointerAction::Up(b) if b == button => captured = None,
                    _ => {}
                }
            }
        }
        captured
    }

    /// Queue a mapped pointer event for an owner-visible surface with a matching frame.
    pub fn queue_pointer(
        &mut self,
        surface: SurfaceKey,
        view: ViewSize,
        x: f32,
        y: f32,
        action: PointerAction,
    ) -> Result<InputId, Error> {
        self.ensure_owner()?;
        let (target, fallback) = match action {
            PointerAction::Up(button) => {
                let (target, last) = self.capture(button).ok_or(Error::InvalidAction)?;
                (target, Some(last))
            }
            PointerAction::Down(button) if self.capture(button).is_some() => {
                return Err(Error::InvalidAction);
            }
            _ => (surface, None),
        };
        self.require_surface_presented(target)?;
        // Never reinterpret another window's coordinates on the captured surface.
        // A minimized view may already be zero-sized when the button comes up.
        let point =
            if target == surface && (fallback.is_none() || view.width > 0 && view.height > 0) {
                self.map_pointer(target, view, x, y)?
            } else {
                None
            }
            .or(fallback)
            .ok_or(Error::BlackBar)?;
        self.queue_event(QueuedEvent::Pointer {
            surface: target,
            point,
            action,
        })
    }

    /// Queue a key event for the modal-routed focus owner's presented surface.
    pub fn queue_key(&mut self, code: u32, down: bool) -> Result<InputId, Error> {
        self.ensure_owner()?;
        if self.snapshot.is_none() {
            return Err(Error::Refused(Refusal::NotAttached));
        }
        let surface = self.focused.ok_or(Error::NotPresented)?;
        self.require_surface_presented(surface)?;
        self.queue_event(QueuedEvent::Key {
            surface,
            code,
            down,
        })
    }

    /// Queue a native window action; only the authorized control owner can issue it.
    pub fn queue_action(
        &mut self,
        surface: SurfaceKey,
        action: WindowAction,
    ) -> Result<InputId, Error> {
        self.ensure_owner()?;
        if let WindowAction::Resize { width, height } = action
            && (width == 0
                || height == 0
                || width > MAX_SURFACE_DIMENSION
                || height > MAX_SURFACE_DIMENSION)
        {
            return Err(Error::InvalidAction);
        }
        self.surface(surface)?;
        self.require_surface_presented(surface)?;
        self.queue_event(QueuedEvent::Action { surface, action })
    }

    fn validate_event(&self, event: QueuedEvent) -> Result<(), Error> {
        self.ensure_owner()?;
        match event {
            QueuedEvent::Pointer { surface, .. } | QueuedEvent::Action { surface, .. } => {
                self.require_surface_presented(surface)
            }
            QueuedEvent::Key { surface, .. } => {
                if self.focused != Some(surface) {
                    return Err(Error::Refused(Refusal::StaleInput));
                }
                self.require_surface_presented(surface)
            }
        }
    }

    fn record_held(&mut self, event: QueuedEvent) {
        match event {
            QueuedEvent::Pointer {
                surface,
                action,
                point,
            } => match action {
                PointerAction::Move => {
                    for (held, last) in &mut self.held {
                        if held.surface() == surface && last.is_some() {
                            *last = Some(point);
                        }
                    }
                }
                PointerAction::Down(button) => {
                    self.held
                        .insert(HeldInput::PointerButton { surface, button }, Some(point));
                }
                PointerAction::Up(button) => {
                    self.held
                        .remove(&HeldInput::PointerButton { surface, button });
                }
            },
            QueuedEvent::Key {
                surface,
                code,
                down,
            } => {
                let held = HeldInput::Key { surface, code };
                if down {
                    self.held.insert(held, None);
                } else {
                    self.held.remove(&held);
                }
            }
            QueuedEvent::Action { .. } => {}
        }
    }

    /// Consume in queue order after rechecking owner, focus and surface frame.
    /// A release must never overtake a pending press. Leave an out-of-order
    /// event queued for retry when the earlier events have been dispatched.
    pub fn dispatch(&mut self, id: InputId) -> Result<QueuedEvent, Error> {
        let event = *self
            .queued
            .get(&id)
            .ok_or(Error::Refused(Refusal::StaleInput))?;
        if self
            .queued
            .first_key_value()
            .is_some_and(|(&first, _)| first != id)
        {
            return Err(Error::InvalidAction);
        }
        if let Err(error) = self.validate_event(event) {
            self.queued.remove(&id);
            let _ = self.session.dispatch_input(id);
            return Err(error);
        }
        if let Err(reason) = self.session.dispatch_input(id) {
            self.queued.remove(&id);
            return Err(Error::Refused(reason));
        }
        self.queued.remove(&id);
        self.record_held(event);
        Ok(event)
    }

    /// Route client focus through modal dialogs; changing focus tears down queued/held input.
    pub fn focus_surface(&mut self, target: SurfaceKey) -> Result<FocusChange, Error> {
        let next = self
            .snapshot
            .as_ref()
            .ok_or(Error::Refused(Refusal::NotAttached))?
            .route_focus(target)?;
        let previous = self.focused;
        let mut release = ReleaseReport::default();
        if previous != Some(next) {
            release = self.emergency_release();
            self.focused = Some(next);
        }
        Ok(FocusChange {
            previous,
            current: Some(next),
            release,
        })
    }

    /// Local emergency release: clears queued and held input without requiring a live host.
    pub fn emergency_release(&mut self) -> ReleaseReport {
        self.input = None;
        let dropped_events = self.discard_queued();
        let released = std::mem::take(&mut self.held).into_keys().collect();
        ReleaseReport {
            released,
            dropped_events,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{AttachRequest, AttachmentResult, PresentationId, Role};

    fn key(window: u64, incarnation: u64) -> SurfaceKey {
        SurfaceKey::new(WindowId::new(window), Incarnation::new(incarnation))
    }

    fn control_scope(presentation: u64) -> Scope {
        Scope {
            presentation: PresentationId::new(presentation),
            role: Role::Control,
        }
    }

    fn affirmative(request: AttachRequest, generation: u64, scope: Scope) -> AttachmentResponse {
        AttachmentResponse {
            request: request.request,
            selection_revision: request.selection_revision,
            result: AttachmentResult::Affirmative {
                generation,
                isolation_verified: true,
                scope,
            },
        }
    }

    fn attached(role: Role, generation: u64) -> (WindowController, AttachRequest) {
        let mut controller = WindowController::new();
        controller.negotiate(WorkOffer::Compatible);
        let scope = Scope {
            presentation: PresentationId::new(77),
            role,
        };
        let begin = controller.begin_attach(scope).unwrap();
        controller
            .receive_attachment(affirmative(begin.request, generation, scope))
            .unwrap();
        (controller, begin.request)
    }

    fn stamp(request: AttachRequest, generation: u64) -> FrameStamp {
        FrameStamp {
            generation,
            selection_revision: request.selection_revision,
            presentation: request.scope.presentation,
        }
    }

    fn surface(key: SurfaceKey, kind: SurfaceKind, parent: Option<SurfaceKey>) -> Surface {
        Surface {
            key,
            kind,
            parent,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            scale_pct: 100,
        }
    }

    fn snapshot(
        request: AttachRequest,
        generation: u64,
        revision: u64,
        surfaces: Vec<Surface>,
        focused: Option<SurfaceKey>,
    ) -> SurfaceSnapshot {
        SurfaceSnapshot {
            stamp: stamp(request, generation),
            revision,
            surfaces,
            focused,
        }
    }

    fn frame(
        request: AttachRequest,
        generation: u64,
        surface: SurfaceKey,
        revision: u64,
    ) -> SurfaceFrame {
        SurfaceFrame {
            snapshot_revision: 1,
            stamp: stamp(request, generation),
            surface,
            revision,
        }
    }

    fn two_surfaces() -> (Surface, Surface) {
        let monitor = surface(key(1, 1), SurfaceKind::Monitor, None);
        let app = surface(key(2, 1), SurfaceKind::Application, None);
        (monitor, app)
    }

    #[test]
    fn losing_the_last_presented_window_retires_clipboard_and_audio_consent() {
        use crate::workstation::AudioDirection::{Microphone, Playback};
        let (mut controller, request) = attached(Role::Control, 10);
        let (_, mut app) = two_surfaces();
        let current = stamp(request, 10);
        controller
            .apply_snapshot(snapshot(request, 10, 1, vec![app], Some(app.key)))
            .unwrap();
        assert!(controller.begin_clipboard(current).is_err());
        controller
            .accept_surface_frame(frame(request, 10, app.key, 1))
            .unwrap();
        let audio = [Playback, Microphone].map(|d| controller.begin_audio(current, d).unwrap());
        let binding = controller.begin_clipboard(current).unwrap();
        assert!(binding.check(controller.session()).is_ok());
        app.key = key(2, 2);
        controller
            .apply_snapshot(snapshot(request, 10, 2, vec![app], Some(app.key)))
            .unwrap();
        assert!(binding.check(controller.session()).is_err());
        assert!(controller.begin_clipboard(current).is_err());
        let mut next = frame(request, 10, app.key, 1);
        next.snapshot_revision = 2;
        controller.accept_surface_frame(next).unwrap();
        assert!(binding.check(controller.session()).is_err());
        // The replacement can use the same frame stamp. Old consent must
        // stay retired even once the replacement has been presented.
        for old in audio {
            assert!(!old.is_active());
            assert!(old.check(controller.session()).is_err());
        }
        let mic = controller.begin_audio(current, Microphone).unwrap();
        let speakers = controller.begin_audio(current, Playback).unwrap();
        controller.stop_audio(Microphone);
        assert!(mic.check(controller.session()).is_err());
        assert!(speakers.check(controller.session()).is_ok());
        let fresh = controller.begin_clipboard(current).unwrap();
        assert!(fresh.check(controller.session()).is_ok());
        controller.connection_lost();
        assert!(fresh.check(controller.session()).is_err());
        assert!(speakers.check(controller.session()).is_err());
    }

    #[test]
    fn two_simultaneous_surfaces_frames_mapping_actions_and_held_input() {
        let (mut controller, request) = attached(Role::Control, 10);
        let (monitor, mut app) = two_surfaces();
        app.bounds.width = 1920;
        app.bounds.height = 1080;
        app.scale_pct = 150;
        controller
            .apply_snapshot(snapshot(request, 10, 1, vec![monitor, app], Some(app.key)))
            .unwrap();
        assert_eq!(controller.snapshot().unwrap().surfaces.len(), 2);

        // Owner reuse is impossible until the first frame for that exact surface arrives.
        assert_eq!(
            controller.queue_pointer(
                app.key,
                ViewSize {
                    width: 1000,
                    height: 1000
                },
                500.0,
                500.0,
                PointerAction::Move,
            ),
            Err(Error::NotPresented)
        );
        controller
            .accept_surface_frame(frame(request, 10, monitor.key, 1))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 10, app.key, 1))
            .unwrap();

        // Letterbox bars reject input; the image maps to physical and DPI-aware logical pixels.
        let view = ViewSize {
            width: 1000,
            height: 1000,
        };
        let layout = app.fit_in(view).unwrap();
        let bars = layout.bars(view);
        assert!(bars.top > 200.0 && bars.bottom > 200.0 && bars.left.abs() < 1e-3);
        assert_eq!(
            controller.map_pointer(app.key, view, 10.0, 10.0).unwrap(),
            None
        );
        let point = controller
            .map_pointer(app.key, view, 500.0, 500.0)
            .unwrap()
            .unwrap();
        assert_eq!((point.physical_x, point.physical_y), (960, 540));
        assert_eq!((point.logical_x, point.logical_y), (640, 360));
        assert_eq!(
            controller.queue_pointer(app.key, view, 10.0, 10.0, PointerAction::Move),
            Err(Error::BlackBar)
        );

        let move_id = controller
            .queue_pointer(app.key, view, 500.0, 500.0, PointerAction::Move)
            .unwrap();
        let down_id = controller
            .queue_pointer(app.key, view, 500.0, 500.0, PointerAction::Down(1))
            .unwrap();
        let key_down = controller.queue_key(65, true).unwrap();
        assert_eq!(
            controller.dispatch(move_id).unwrap(),
            QueuedEvent::Pointer {
                surface: app.key,
                point,
                action: PointerAction::Move,
            }
        );
        assert_eq!(
            controller.dispatch(down_id).unwrap(),
            QueuedEvent::Pointer {
                surface: app.key,
                point,
                action: PointerAction::Down(1),
            }
        );
        assert_eq!(
            controller.dispatch(key_down).unwrap(),
            QueuedEvent::Key {
                surface: app.key,
                code: 65,
                down: true,
            }
        );
        assert_eq!(controller.held_inputs().len(), 2);
        assert_eq!(
            controller.dispatch(key_down),
            Err(Error::Refused(Refusal::StaleInput))
        );

        // Native actions are bounded and delivered once.
        assert_eq!(
            controller.queue_action(
                app.key,
                WindowAction::Resize {
                    width: 0,
                    height: 10
                }
            ),
            Err(Error::InvalidAction)
        );
        for action in [
            WindowAction::Resize {
                width: 1280,
                height: 720,
            },
            WindowAction::Minimize,
            WindowAction::Close,
            WindowAction::RequestFocus,
        ] {
            let id = controller.queue_action(app.key, action).unwrap();
            assert_eq!(
                controller.dispatch(id).unwrap(),
                QueuedEvent::Action {
                    surface: app.key,
                    action,
                }
            );
        }

        let up = controller
            .queue_pointer(app.key, view, 500.0, 500.0, PointerAction::Up(1))
            .unwrap();
        controller.dispatch(up).unwrap();
        assert_eq!(
            controller.held_inputs(),
            vec![HeldInput::Key {
                surface: app.key,
                code: 65,
            }]
        );
        assert!(!controller.may_fallback_to_desktop());
    }

    #[test]
    fn snapshots_reject_malformed_or_unsafe_graphs_atomically() {
        let (mut controller, request) = attached(Role::Control, 1);
        let base = stamp(request, 1);
        let app_key = key(2, 1);
        let dialog_key = key(3, 1);
        let mut dialog = surface(dialog_key, SurfaceKind::Dialog, Some(app_key));
        dialog.modal = true;
        let app = surface(app_key, SurfaceKind::Application, None);

        let invalid = [
            SurfaceSnapshot {
                stamp: base,
                revision: 0,
                surfaces: vec![app],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![],
                focused: Some(app_key),
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![Surface {
                    key: key(0, 1),
                    ..app
                }],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![Surface {
                    key: key(2, 0),
                    ..app
                }],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![
                    app,
                    Surface {
                        key: key(2, 2),
                        ..app
                    },
                ],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![Surface {
                    bounds: Rect {
                        x: i32::MAX,
                        y: 0,
                        width: 2,
                        height: 2,
                    },
                    ..app
                }],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![Surface {
                    scale_pct: 10,
                    ..app
                }],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![Surface {
                    kind: SurfaceKind::Monitor,
                    parent: Some(app_key),
                    ..app
                }],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![surface(dialog_key, SurfaceKind::Dialog, None)],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![
                    app,
                    surface(dialog_key, SurfaceKind::Dialog, Some(key(99, 1))),
                ],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![
                    app,
                    Surface {
                        parent: Some(key(1, 1)),
                        ..dialog
                    },
                ],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![
                    app,
                    surface(dialog_key, SurfaceKind::Dialog, Some(dialog_key)),
                ],
                focused: None,
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![app, dialog],
                focused: Some(key(8, 1)),
            },
            SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![Surface {
                    parent: Some(app_key),
                    ..dialog
                }],
                focused: None,
            },
        ];
        for (index, candidate) in invalid.into_iter().enumerate() {
            let error = controller.apply_snapshot(candidate.clone()).unwrap_err();
            assert!(
                matches!(error, Error::InvalidSnapshot(_)),
                "case {index}: {error:?}"
            );
            assert!(controller.snapshot().is_none());
        }

        // A parent cycle longer than a self-loop is rejected too.
        let a_key = key(10, 1);
        let b_key = key(11, 1);
        let mut a = surface(a_key, SurfaceKind::Dialog, Some(b_key));
        let mut b = surface(b_key, SurfaceKind::Dialog, Some(a_key));
        a.modal = true;
        b.modal = true;
        assert_eq!(
            controller.apply_snapshot(SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: vec![a, b],
                focused: None,
            }),
            Err(Error::InvalidSnapshot(SurfaceError::ParentCycle))
        );

        // Too many surfaces is bounded.
        let many: Vec<Surface> = (0..=MAX_SURFACES)
            .map(|index| surface(key(index as u64 + 1, 1), SurfaceKind::Application, None))
            .collect();
        assert_eq!(
            controller.apply_snapshot(SurfaceSnapshot {
                stamp: base,
                revision: 1,
                surfaces: many,
                focused: None,
            }),
            Err(Error::InvalidSnapshot(SurfaceError::TooMany))
        );

        // Cross-generation and wrong-presentation snapshots never activate.
        let (monitor, app) = two_surfaces();
        assert_eq!(
            controller.apply_snapshot(SurfaceSnapshot {
                stamp: FrameStamp {
                    generation: 0,
                    ..base
                },
                revision: 1,
                surfaces: vec![monitor, app],
                focused: Some(app.key),
            }),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            controller.apply_snapshot(SurfaceSnapshot {
                stamp: FrameStamp {
                    selection_revision: base.selection_revision + 1,
                    ..base
                },
                revision: 1,
                surfaces: vec![monitor, app],
                focused: Some(app.key),
            }),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        controller
            .apply_snapshot(snapshot(request, 1, 2, vec![monitor, app], Some(app.key)))
            .unwrap();
        // Same or older snapshot revision is stale and leaves existing state intact.
        assert_eq!(
            controller.apply_snapshot(snapshot(
                request,
                1,
                2,
                vec![monitor, app],
                Some(monitor.key),
            )),
            Err(Error::StaleSnapshot)
        );
        assert_eq!(controller.focused(), Some(app.key));
    }

    #[test]
    fn modal_dialogs_route_focus_within_their_owner_tree_only() {
        let (mut controller, request) = attached(Role::Control, 3);
        let app_a = surface(key(1, 1), SurfaceKind::Application, None);
        let app_b = surface(key(2, 1), SurfaceKind::Application, None);
        let dialog = Surface {
            modal: true,
            ..surface(key(3, 1), SurfaceKind::Dialog, Some(app_a.key))
        };
        let nested = Surface {
            modal: true,
            ..surface(key(4, 1), SurfaceKind::Dialog, Some(dialog.key))
        };
        let child = surface(key(5, 1), SurfaceKind::Dialog, Some(dialog.key));
        controller
            .apply_snapshot(snapshot(
                request,
                3,
                1,
                vec![app_a, app_b, dialog, nested, child],
                Some(app_a.key),
            ))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 3, app_a.key, 1))
            .unwrap();
        assert_eq!(
            controller.queue_action(app_a.key, WindowAction::Close),
            Err(Error::ModalBlocked)
        );
        assert_eq!(
            controller.queue_pointer(
                app_a.key,
                ViewSize {
                    width: 1920,
                    height: 1080
                },
                80.,
                80.,
                PointerAction::Down(1)
            ),
            Err(Error::ModalBlocked)
        );
        // Host focus on the owner is routed to the deepest modal dialog.
        assert_eq!(controller.focused(), Some(nested.key));
        let change = controller.focus_surface(child.key).unwrap();
        assert_eq!(change.current, Some(nested.key));
        let change = controller.focus_surface(app_b.key).unwrap();
        assert_eq!(change.current, Some(app_b.key));
        assert_eq!(change.previous, Some(nested.key));
        assert!(!controller.may_fallback_to_desktop());
    }

    #[test]
    fn id_reincarnation_cross_generation_and_role_changes_retire_old_events() {
        let (mut controller, request) = attached(Role::Control, 5);
        let (monitor, app) = two_surfaces();
        controller
            .apply_snapshot(snapshot(request, 5, 1, vec![monitor, app], Some(app.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 5, app.key, 1))
            .unwrap();
        let queued = controller
            .queue_pointer(
                app.key,
                ViewSize {
                    width: 1920,
                    height: 1080,
                },
                100.0,
                100.0,
                PointerAction::Down(2),
            )
            .unwrap();

        // Cross-generation frames, wrong revisions and old incarnations are rejected.
        assert_eq!(
            controller.accept_surface_frame(frame(request, 4, app.key, 2)),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            controller.accept_surface_frame(frame(request, 5, app.key, 1)),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            controller.accept_surface_frame(frame(request, 5, key(99, 1), 2)),
            Err(Error::UnknownSurface)
        );

        // Same numeric window ID, new incarnation: old frame and queued event are invalid.
        let reused = surface(key(app.key.window.raw(), 2), SurfaceKind::Application, None);
        controller
            .apply_snapshot(snapshot(
                request,
                5,
                2,
                vec![monitor, reused],
                Some(reused.key),
            ))
            .unwrap();
        assert_eq!(
            controller.accept_surface_frame(frame(request, 5, app.key, 20)),
            Err(Error::UnknownSurface)
        );
        assert_eq!(
            controller.queue_pointer(
                reused.key,
                ViewSize {
                    width: 1920,
                    height: 1080,
                },
                100.0,
                100.0,
                PointerAction::Move,
            ),
            Err(Error::NotPresented)
        );
        assert_eq!(
            controller.dispatch(queued),
            Err(Error::Refused(Refusal::StaleInput))
        );
        assert_eq!(controller.session().queued_input_len(), 0);

        // Role/selection change clears snapshot, frames, focus, held and queue.
        controller
            .accept_surface_frame(SurfaceFrame {
                snapshot_revision: 2,
                ..frame(request, 5, reused.key, 1)
            })
            .unwrap();
        let key_id = controller.queue_key(9, true).unwrap();
        controller.dispatch(key_id).unwrap();
        assert_eq!(controller.held_inputs().len(), 1);
        let pending = controller.queue_key(10, true).unwrap();
        let next_scope = control_scope(77);
        let begin = controller.begin_attach(next_scope).unwrap();
        assert!(begin.effects.release_input && begin.effects.clear_frames);
        assert!(controller.snapshot().is_none());
        assert!(controller.held_inputs().is_empty());
        assert_eq!(controller.queued_len(), 0);
        assert_eq!(
            controller.dispatch(pending),
            Err(Error::Refused(Refusal::StaleInput))
        );
        controller
            .receive_attachment(affirmative(begin.request, 6, next_scope))
            .unwrap();
        assert_eq!(
            controller.queue_key(1, true),
            Err(Error::Refused(Refusal::NotAttached))
        );

        // A viewer can never control input, actions or focus-targeted events.
        let (mut viewer, viewer_request) = attached(Role::Viewer, 7);
        let (monitor, app) = two_surfaces();
        viewer
            .apply_snapshot(snapshot(
                viewer_request,
                7,
                1,
                vec![monitor, app],
                Some(app.key),
            ))
            .unwrap();
        viewer
            .accept_surface_frame(frame(viewer_request, 7, app.key, 1))
            .unwrap();
        assert_eq!(
            viewer.queue_key(1, true),
            Err(Error::Refused(Refusal::NotOwner))
        );
        assert_eq!(
            viewer.queue_pointer(
                app.key,
                ViewSize {
                    width: 1920,
                    height: 1080
                },
                10.0,
                10.0,
                PointerAction::Move,
            ),
            Err(Error::Refused(Refusal::NotOwner))
        );
        assert_eq!(
            viewer.queue_action(app.key, WindowAction::Close),
            Err(Error::Refused(Refusal::NotOwner))
        );
        assert!(!viewer.may_fallback_to_desktop());

        // Refused owner attach and isolation loss never silently fall back to Desktop.
        let (mut refused, request2) = attached(Role::Control, 8);
        let (monitor, app) = two_surfaces();
        refused
            .apply_snapshot(snapshot(request2, 8, 1, vec![monitor, app], Some(app.key)))
            .unwrap();
        let effects = refused.lose(LossReason::IsolationLost);
        assert!(effects.stop_media && effects.clear_frames && effects.release_input);
        assert_eq!(refused.session().phase(), Phase::Blocked);
        assert!(refused.snapshot().is_none());
        assert!(!refused.may_fallback_to_desktop());
        assert_eq!(
            refused.queue_key(1, true),
            Err(Error::Refused(Refusal::Blocked))
        );
    }

    #[test]
    fn closing_the_final_window_blanks_the_selection_and_fences_old_input() {
        let (mut controller, request) = attached(Role::Control, 9);
        let (_, app) = two_surfaces();
        controller
            .apply_snapshot(snapshot(request, 9, 1, vec![app], Some(app.key)))
            .unwrap();
        let old_frame = frame(request, 9, app.key, 1);
        controller.accept_surface_frame(old_frame).unwrap();
        let down = controller.queue_key(5, true).unwrap();
        controller.dispatch(down).unwrap();
        let queued = controller
            .queue_action(app.key, WindowAction::Close)
            .unwrap();

        // A blank snapshot from a different scope cannot clear this window.
        assert!(
            controller
                .apply_snapshot(snapshot(request, 8, 2, vec![], None))
                .is_err()
        );
        assert_eq!(
            controller.session().presented_frame(),
            Some(old_frame.stamp)
        );
        let released = controller
            .apply_snapshot(snapshot(request, 9, 2, vec![], None))
            .unwrap();
        assert_eq!(released.dropped_events, 1);
        assert_eq!(
            released.released,
            vec![HeldInput::Key {
                surface: app.key,
                code: 5
            }]
        );
        assert_eq!(controller.focused(), None);
        assert_eq!(controller.session().presented_frame(), None);
        assert_eq!(controller.session().queued_input_len(), 0);
        assert!(controller.dispatch(queued).is_err());
        assert!(controller.queue_key(7, true).is_err());
        assert_eq!(
            controller.accept_surface_frame(old_frame),
            Err(Error::UnknownSurface)
        );
        assert_eq!(
            controller.apply_snapshot(snapshot(request, 9, 1, vec![app], Some(app.key))),
            Err(Error::StaleSnapshot)
        );
    }

    #[test]
    fn dismissing_a_modal_and_changing_host_focus_need_fresh_pixels() {
        let (mut controller, request) = attached(Role::Control, 9);
        let (monitor, app) = two_surfaces();
        let dialog = Surface {
            modal: true,
            ..surface(key(3, 1), SurfaceKind::Dialog, Some(app.key))
        };
        let layout =
            |revision, surfaces, focus| snapshot(request, 9, revision, surfaces, Some(focus));
        controller
            .apply_snapshot(layout(1, vec![monitor, app], monitor.key))
            .unwrap();
        for item in [monitor, app] {
            controller
                .accept_surface_frame(frame(request, 9, item.key, 1))
                .unwrap();
        }
        let delayed = controller
            .queue_action(app.key, WindowAction::Close)
            .unwrap();
        controller
            .apply_snapshot(layout(2, vec![monitor, app, dialog], monitor.key))
            .unwrap();
        assert!(controller.dispatch(delayed).is_err());
        // The parent can still be drawn behind a modal.
        controller
            .accept_surface_frame(SurfaceFrame {
                snapshot_revision: 2,
                ..frame(request, 9, app.key, 2)
            })
            .unwrap();
        controller
            .apply_snapshot(layout(3, vec![monitor, app], monitor.key))
            .unwrap();
        assert_eq!(
            controller.queue_action(app.key, WindowAction::Close),
            Err(Error::NotPresented)
        );
        let key = controller.queue_key(5, true).unwrap();
        controller.dispatch(key).unwrap();
        controller
            .accept_surface_frame(SurfaceFrame {
                snapshot_revision: 3,
                ..frame(request, 9, app.key, 3)
            })
            .unwrap();
        let released = controller
            .apply_snapshot(layout(4, vec![monitor, app], app.key))
            .unwrap();
        assert_eq!(released.released.len(), 1);
        assert_eq!(controller.queue_key(7, true), Err(Error::NotPresented));
        controller
            .accept_surface_frame(SurfaceFrame {
                snapshot_revision: 4,
                ..frame(request, 9, app.key, 4)
            })
            .unwrap();
        assert!(controller.queue_key(7, true).is_ok());
    }

    #[test]
    fn button_release_follows_the_press_across_letterbox_and_window_boundaries() {
        let (mut controller, request) = attached(Role::Control, 9);
        let (monitor, app) = two_surfaces();
        let view = ViewSize {
            width: 1000,
            height: 1000,
        };
        controller
            .apply_snapshot(snapshot(request, 9, 1, vec![monitor, app], Some(app.key)))
            .unwrap();
        for item in [monitor, app] {
            controller
                .accept_surface_frame(frame(request, 9, item.key, 1))
                .unwrap();
        }
        for (target, y) in [(app.key, 10.0), (monitor.key, 500.0)] {
            let down = controller
                .queue_pointer(app.key, view, 500.0, 500.0, PointerAction::Down(1))
                .unwrap();
            controller.dispatch(down).unwrap();
            let up = controller
                .queue_pointer(target, view, 10.0, y, PointerAction::Up(1))
                .unwrap();
            assert_eq!(
                controller.dispatch(up).unwrap(),
                QueuedEvent::Pointer {
                    surface: app.key,
                    point: app.map_pointer(view, 500.0, 500.0).unwrap().unwrap(),
                    action: PointerAction::Up(1),
                }
            );
            assert!(controller.held_inputs().is_empty());
        }
        let down = controller
            .queue_pointer(app.key, view, 500.0, 500.0, PointerAction::Down(1))
            .unwrap();
        let minimized = ViewSize {
            width: 0,
            height: 0,
        };
        let up = controller
            .queue_pointer(app.key, minimized, 10.0, 10.0, PointerAction::Up(1))
            .unwrap();
        assert_eq!(controller.dispatch(up), Err(Error::InvalidAction));
        controller.dispatch(down).unwrap();
        controller.dispatch(up).unwrap();
        assert!(controller.held_inputs().is_empty());
    }

    #[test]
    fn resized_window_needs_pixels_from_the_new_snapshot_before_input() {
        let (mut controller, request) = attached(Role::Control, 9);
        let (monitor, mut app) = two_surfaces();
        controller
            .apply_snapshot(snapshot(request, 9, 1, vec![monitor, app], Some(app.key)))
            .unwrap();
        assert!(controller.session().presented_frame().is_none());
        controller
            .accept_surface_frame(frame(request, 9, app.key, 1))
            .unwrap();
        let held = controller.queue_key(5, true).unwrap();
        controller.dispatch(held).unwrap();
        let delayed = controller.queue_key(7, true).unwrap();
        app.bounds.width -= 10;
        let release = controller
            .apply_snapshot(snapshot(request, 9, 2, vec![monitor, app], Some(app.key)))
            .unwrap();
        assert_eq!(release.dropped_events, 1);
        assert_eq!(
            release.released,
            vec![HeldInput::Key {
                surface: app.key,
                code: 5
            }]
        );
        assert!(controller.dispatch(delayed).is_err());
        let stale = frame(request, 9, app.key, 2);
        assert_eq!(
            controller.accept_surface_frame(stale),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(controller.queue_key(5, true), Err(Error::NotPresented));
        controller
            .accept_surface_frame(SurfaceFrame {
                snapshot_revision: 2,
                ..stale
            })
            .unwrap();
        assert!(controller.queue_key(5, true).is_ok());
    }

    #[test]
    fn focus_loss_and_disconnect_tear_down_queued_and_held_input_safely() {
        let (mut controller, request) = attached(Role::Control, 9);
        let (monitor, app) = two_surfaces();
        controller
            .apply_snapshot(snapshot(request, 9, 1, vec![monitor, app], Some(app.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 9, app.key, 1))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 9, monitor.key, 1))
            .unwrap();
        let held_id = controller
            .queue_pointer(
                app.key,
                ViewSize {
                    width: 1920,
                    height: 1080,
                },
                10.0,
                10.0,
                PointerAction::Down(1),
            )
            .unwrap();
        controller.dispatch(held_id).unwrap();
        let key_id = controller.queue_key(4, true).unwrap();
        controller.dispatch(key_id).unwrap();
        let pending = controller.queue_key(5, true).unwrap();
        assert_eq!(controller.session().queued_input_len(), 1);

        let change = controller.focus_surface(monitor.key).unwrap();
        assert_eq!(change.release.released.len(), 2);
        assert_eq!(change.release.dropped_events, 1);
        assert_eq!(controller.session().queued_input_len(), 0);
        assert_eq!(controller.queued_len(), 0);
        assert!(controller.held_inputs().is_empty());
        assert_eq!(
            controller.dispatch(pending),
            Err(Error::Refused(Refusal::StaleInput))
        );

        // Emergency release works locally even after going offline; disconnect clears all state.
        let key_id = controller.queue_key(6, true).unwrap();
        controller.dispatch(key_id).unwrap();
        let report = controller.emergency_release();
        assert_eq!(report.released.len(), 1);
        assert!(controller.held_inputs().is_empty());

        let pending = controller.queue_key(7, true).unwrap();
        let disconnected = controller.disconnect();
        assert!(!disconnected.signed_out && disconnected.effects.keep_work_running);
        assert!(controller.snapshot().is_none());
        assert_eq!(controller.queued_len(), 0);
        assert_eq!(controller.session().queued_input_len(), 0);
        assert_eq!(
            controller.dispatch(pending),
            Err(Error::Refused(Refusal::StaleInput))
        );
        assert_eq!(
            controller.accept_surface_frame(frame(request, 9, app.key, 2)),
            Err(Error::Refused(Refusal::NotAttached))
        );
        let offline = controller.emergency_release();
        assert!(offline.released.is_empty() && offline.dropped_events == 0);
        assert_eq!(
            controller.focus_surface(app.key),
            Err(Error::Refused(Refusal::NotAttached))
        );
        assert!(!controller.may_fallback_to_desktop());
    }
}
