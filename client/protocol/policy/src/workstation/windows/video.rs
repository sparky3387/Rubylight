//! Local authenticated video subscription policy on [`WindowController`].
//!
//! A subscription begins with [`WindowController::reserve_video`] on an attached
//! scope (control owner or viewer, without requiring prior presentation), keeps
//! any working presentation intact until a validated snapshot installs via
//! [`VideoReservation::install`], and binds receiver resources to an opaque
//! lease whose lifetime ends immediately on binding drop, replacement, external
//! snapshot change, stop, teardown, or controller drop.

use super::{
    Error, ReleaseReport, SurfaceError, SurfaceFrame, SurfaceKey, SurfaceSnapshot, WindowController,
};
use crate::workstation::{Consent, FrameStamp, Refusal};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, Weak};

struct PendingReservation {
    stamp: FrameStamp,
    revision: u64,
}

struct VideoResources {
    _receiver: Arc<dyn Send + Sync>,
    consents: Vec<Weak<Consent>>,
}

impl Drop for VideoResources {
    fn drop(&mut self) {
        for consent in self.consents.iter().filter_map(Weak::upgrade) {
            consent.retire();
        }
    }
}

struct VideoLease {
    resources: Mutex<Option<VideoResources>>,
}

impl VideoLease {
    fn new(resources: Arc<dyn Send + Sync>) -> Self {
        Self {
            resources: Mutex::new(Some(VideoResources {
                _receiver: resources,
                consents: Vec::new(),
            })),
        }
    }

    fn is_live(&self) -> bool {
        self.resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    fn retire(&self) {
        let dropped = self
            .resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(dropped);
    }
}

#[derive(Default)]
pub(in crate::workstation) struct VideoState {
    pending: Option<Arc<PendingReservation>>,
    active: Option<Weak<VideoLease>>,
    seen_surfaces: BTreeSet<SurfaceKey>,
}

impl std::fmt::Debug for VideoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoState")
            .field("pending", &self.pending.is_some())
            .field("active", &self.active.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for VideoState {
    fn drop(&mut self) {
        self.retire_active();
    }
}

impl VideoState {
    pub(in crate::workstation) const fn new() -> Self {
        Self {
            pending: None,
            active: None,
            seen_surfaces: BTreeSet::new(),
        }
    }

    pub(super) fn has_active_or_orphaned(&self) -> bool {
        self.active.is_some()
    }

    pub(in crate::workstation) fn is_orphaned(&self) -> bool {
        self.active
            .as_ref()
            // A concurrent consent registration may temporarily keep the
            // allocation alive after the decoder has retired the resources.
            .is_some_and(|lease| lease.upgrade().is_none_or(|active| !active.is_live()))
    }

    /// The binding can be dropped on a decoder thread without a new client
    /// event. Retire even idle clipboard and audio streams at that point.
    pub(in crate::workstation) fn track_consent(
        &self,
        consent: &Arc<Consent>,
    ) -> Result<(), Refusal> {
        let Some(active) = &self.active else {
            return Ok(());
        };
        let lease = active.upgrade().ok_or(Refusal::StaleFrame)?;
        let mut slot = lease.resources.lock().map_err(|_| Refusal::StaleFrame)?;
        let resources = slot.as_mut().ok_or(Refusal::StaleFrame)?;
        // The session owns at most three consents and replaces one at a
        // time. Never accumulate old bindings on repeated local toggles.
        resources.consents.retain(|prior| prior.strong_count() != 0);
        resources.consents.push(Arc::downgrade(consent));
        Ok(())
    }

    pub(super) fn retire_active(&mut self) {
        if let Some(lease) = self.active.take().and_then(|weak| weak.upgrade()) {
            lease.retire();
        }
    }

    pub(super) fn retire_stale_pending(&mut self, installed_revision: u64) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.revision <= installed_revision)
        {
            self.pending = None;
        }
    }

    pub(super) fn clear_all(&mut self) {
        self.pending = None;
        self.retire_active();
        self.seen_surfaces.clear();
    }

    fn matches_pending(
        &self,
        token: &Weak<PendingReservation>,
        stamp: FrameStamp,
        revision: u64,
    ) -> bool {
        self.pending.as_ref().is_some_and(|active| {
            token.ptr_eq(&Arc::downgrade(active))
                && active.stamp == stamp
                && active.revision == revision
        })
    }

    fn matches_active(&self, lease: &Arc<VideoLease>) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.ptr_eq(&Arc::downgrade(lease)))
    }
}

/// Non-clonable, opaque reservation for one pending authenticated video
/// subscription on a single [`WindowController`].
pub struct VideoReservation {
    token: Weak<PendingReservation>,
    stamp: FrameStamp,
    revision: u64,
}

impl std::fmt::Debug for VideoReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoReservation")
            .field("stamp", &self.stamp)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl VideoReservation {
    pub const fn stamp(&self) -> FrameStamp {
        self.stamp
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Verify without mutating either the pending reservation or any active
    /// subscription that this reservation is still current on `controller`.
    pub fn check(&self, controller: &WindowController) -> Result<(), Error> {
        if !controller
            .session
            .video
            .matches_pending(&self.token, self.stamp, self.revision)
        {
            return Err(Error::Refused(Refusal::StaleResponse));
        }
        controller.check_media_scope(self.stamp)?;
        self.check_revision(controller)
    }

    fn check_revision(&self, controller: &WindowController) -> Result<(), Error> {
        if self.revision == 0 {
            return Err(Error::InvalidSnapshot(SurfaceError::InvalidRevision));
        }
        if self.revision <= controller.revision_floor {
            return Err(Error::StaleSnapshot);
        }
        Ok(())
    }

    /// Validate that this reservation is still the active pending request on
    /// the initiating `controller`, install `snapshot` atomically, tie
    /// `resources` to the live binding lease, and invalidate any predecessor.
    pub fn install<T: Send + Sync + 'static>(
        self,
        controller: &mut WindowController,
        snapshot: SurfaceSnapshot,
        resources: T,
    ) -> Result<(VideoBinding, Weak<T>, ReleaseReport), Error> {
        if !controller
            .session
            .video
            .matches_pending(&self.token, self.stamp, self.revision)
        {
            return Err(Error::Refused(Refusal::StaleResponse));
        }
        // `self` is consumed by value, so clearing the matched pending slot
        // keeps any active presentation intact on a subsequent validation error.
        controller.session.video.pending = None;

        controller.check_media_scope(self.stamp)?;
        controller.check_media_scope(snapshot.stamp)?;
        if snapshot.stamp != self.stamp {
            return Err(Error::Refused(Refusal::StaleFrame));
        }
        if snapshot.revision == 0 {
            return Err(Error::InvalidSnapshot(SurfaceError::InvalidRevision));
        }
        self.check_revision(controller)?;
        if snapshot.revision != self.revision {
            return Err(Error::StaleSnapshot);
        }
        snapshot.validate().map_err(Error::InvalidSnapshot)?;
        if snapshot
            .surfaces
            .iter()
            .any(|surface| controller.is_reused_surface(surface.key))
        {
            return Err(Error::InvalidSnapshot(SurfaceError::DuplicateWindow));
        }

        // Keep replay protection bounded even for a long-lived attachment.
        // On exhaustion require a new attachment instead of evicting old IDs.
        if controller.session.video.seen_surfaces.len() + snapshot.surfaces.len() > 65_536 {
            return Err(Error::Refused(Refusal::Exhausted));
        }
        let release = controller.apply_snapshot(snapshot)?;
        let resources = Arc::new(resources);
        let weak = Arc::downgrade(&resources);
        let lease = Arc::new(VideoLease::new(resources));
        if let Some(installed) = controller.snapshot.as_ref() {
            for surface in &installed.surfaces {
                controller.session.video.seen_surfaces.insert(surface.key);
            }
        }
        controller.session.video.active = Some(Arc::downgrade(&lease));
        Ok((
            VideoBinding {
                lease,
                stamp: self.stamp,
                revision: self.revision,
            },
            weak,
            release,
        ))
    }
}

/// Non-clonable, opaque lease for the active authenticated video subscription
/// on one [`WindowController`].
///
/// Dropping this binding immediately drops the receiver resources and blocks
/// further input or frame acceptance on the orphaned surfaces until a newer
/// snapshot is installed.
pub struct VideoBinding {
    lease: Arc<VideoLease>,
    stamp: FrameStamp,
    revision: u64,
}

impl std::fmt::Debug for VideoBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoBinding")
            .field("stamp", &self.stamp)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl Drop for VideoBinding {
    fn drop(&mut self) {
        self.lease.retire();
    }
}

impl VideoBinding {
    pub const fn stamp(&self) -> FrameStamp {
        self.stamp
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_active(&self) -> bool {
        self.lease.is_live()
    }

    /// Verify that this exact local binding and its installed snapshot are
    /// still live on `controller`.
    pub fn check(&self, controller: &WindowController) -> Result<FrameStamp, Error> {
        if !self.lease.is_live() || !controller.session.video.matches_active(&self.lease) {
            return Err(Error::Refused(Refusal::StaleResponse));
        }
        controller.check_media_scope(self.stamp)?;
        let snapshot = controller
            .snapshot
            .as_ref()
            .ok_or(Error::Refused(Refusal::StaleResponse))?;
        if snapshot.stamp != self.stamp || snapshot.revision != self.revision {
            return Err(Error::StaleSnapshot);
        }
        Ok(self.stamp)
    }

    /// Verify that this binding is live and `controller` would accept `frame`,
    /// without marking the surface or session presented.
    pub fn check_frame(
        &self,
        controller: &WindowController,
        frame: SurfaceFrame,
    ) -> Result<(), Error> {
        self.check(controller)?;
        controller.validate_surface_frame(frame)
    }

    /// Re-verify this binding and `frame`, then commit presentation through
    /// [`WindowController::accept_surface_frame`].
    pub fn present(
        &self,
        controller: &mut WindowController,
        frame: SurfaceFrame,
    ) -> Result<(), Error> {
        self.check_frame(controller, frame)?;
        controller.commit_surface_frame(frame)
    }
}

impl WindowController {
    fn is_reused_surface(&self, key: SurfaceKey) -> bool {
        self.session.video.seen_surfaces.contains(&key)
            || self
                .snapshot
                .as_ref()
                .is_some_and(|old| old.surfaces.iter().any(|surface| surface.key == key))
            || self.frames.contains_key(&key)
            || self.held.keys().any(|held| held.surface() == key)
            || self.queued.values().any(|event| event.surface() == key)
    }

    /// Reserve a pending authenticated video subscription for `stamp` and
    /// `revision` without disturbing any working presentation or focus.
    ///
    /// Supersedes any older pending reservation on this controller.
    pub fn reserve_video(
        &mut self,
        stamp: FrameStamp,
        revision: u64,
    ) -> Result<VideoReservation, Error> {
        self.check_media_scope(stamp)?;
        if revision == 0 {
            return Err(Error::InvalidSnapshot(SurfaceError::InvalidRevision));
        }
        if revision <= self.revision_floor {
            return Err(Error::StaleSnapshot);
        }
        let pending = self
            .session
            .video
            .pending
            .insert(Arc::new(PendingReservation { stamp, revision }));
        Ok(VideoReservation {
            token: Arc::downgrade(pending),
            stamp,
            revision,
        })
    }

    /// Clear surfaces, pending/active video resources, frames, and held/queued
    /// input without detaching the underlying [`WorkSession`].
    pub fn stop_video(&mut self) -> ReleaseReport {
        self.session.video.pending = None;
        self.session.video.retire_active();
        self.snapshot = None;
        self.frames.clear();
        self.focused = None;
        if let Some(catalog) = &mut self.session.catalog {
            catalog.panel.retire_scene();
        }
        self.session.presented = None;
        self.session.stop_files();
        self.session.stop_clipboard();
        self.session.audio.clear();
        self.session.stop_webauthn();
        self.emergency_release()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AttachRequest, AttachmentResponse, AttachmentResult, AudioDirection, LossReason, Phase,
        PresentationId, Role, Scope, WorkOffer,
        windows::{
            DispatchError, HeldInput, Incarnation, InputBindingError, PointerAction, Rect, Surface,
            SurfaceKind, ViewSize, WindowAction, WindowId,
        },
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    struct DropTracker {
        drops: Arc<AtomicUsize>,
    }

    impl DropTracker {
        fn pair() -> (Self, Arc<AtomicUsize>) {
            let drops = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    drops: Arc::clone(&drops),
                },
                drops,
            )
        }
    }

    impl Drop for DropTracker {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn key(window: u64, incarnation: u64) -> SurfaceKey {
        SurfaceKey::new(WindowId::new(window), Incarnation::new(incarnation))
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
            .receive_attachment(AttachmentResponse {
                request: begin.request.request,
                selection_revision: begin.request.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation,
                    isolation_verified: true,
                    scope,
                },
            })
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

    fn surface(key: SurfaceKey, kind: SurfaceKind) -> Surface {
        Surface {
            key,
            kind,
            parent: None,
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
        stamp: FrameStamp,
        revision: u64,
        surfaces: Vec<Surface>,
        focused: Option<SurfaceKey>,
    ) -> SurfaceSnapshot {
        SurfaceSnapshot {
            stamp,
            revision,
            surfaces,
            focused,
        }
    }

    fn frame(
        stamp: FrameStamp,
        snapshot_revision: u64,
        surface: SurfaceKey,
        revision: u64,
    ) -> SurfaceFrame {
        SurfaceFrame {
            stamp,
            snapshot_revision,
            surface,
            revision,
        }
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn reserve_keeps_working_presentation_and_rejects_stale_callbacks() {
        assert_send_sync::<VideoReservation>();
        assert_send_sync::<VideoBinding>();
        assert_send_sync::<WindowController>();

        let mut dormant = WindowController::new();
        let dummy_stamp = FrameStamp {
            generation: 1,
            selection_revision: 1,
            presentation: PresentationId::new(77),
        };
        assert_eq!(
            dormant.reserve_video(dummy_stamp, 1).unwrap_err(),
            Error::Refused(Refusal::Dormant)
        );

        let (mut controller, request) = attached(Role::Control, 10);
        let active_stamp = stamp(request, 10);
        let app1 = surface(key(2, 1), SurfaceKind::Application);

        // Zero revision and mismatched stamps are refused before any presentation exists.
        assert_eq!(
            controller.reserve_video(active_stamp, 0).unwrap_err(),
            Error::InvalidSnapshot(SurfaceError::InvalidRevision)
        );
        assert_eq!(
            controller
                .reserve_video(
                    FrameStamp {
                        generation: 9,
                        ..active_stamp
                    },
                    1,
                )
                .unwrap_err(),
            Error::Refused(Refusal::StaleFrame)
        );
        assert_eq!(
            controller
                .reserve_video(
                    FrameStamp {
                        presentation: PresentationId::new(99),
                        ..active_stamp
                    },
                    1,
                )
                .unwrap_err(),
            Error::Refused(Refusal::PresentationMismatch)
        );

        let r1 = controller.reserve_video(active_stamp, 1).unwrap();
        assert_eq!(r1.stamp(), active_stamp);
        assert_eq!(r1.revision(), 1);
        let (res1, drops1) = DropTracker::pair();
        let (b1, weak1, release1) = r1
            .install(
                &mut controller,
                snapshot(active_stamp, 1, vec![app1], Some(app1.key)),
                res1,
            )
            .unwrap();
        assert!(release1.released.is_empty() && release1.dropped_events == 0);
        assert!(b1.is_active());
        assert_eq!(b1.stamp(), active_stamp);
        assert_eq!(b1.revision(), 1);
        assert_eq!(b1.check(&controller), Ok(active_stamp));
        assert!(weak1.upgrade().is_some());

        b1.present(&mut controller, frame(active_stamp, 1, app1.key, 1))
            .unwrap();
        let input_binding = controller.begin_input(app1.key).unwrap();
        let held_key = controller.queue_key(65, true).unwrap();
        controller.dispatch(held_key).unwrap();
        let queued_key = controller.queue_key(66, true).unwrap();
        assert_eq!(controller.focused(), Some(app1.key));

        // Reserving a newer revision keeps working presentation, focus, and input intact.
        let r2 = controller.reserve_video(active_stamp, 2).unwrap();
        assert_eq!(controller.focused(), Some(app1.key));
        assert!(b1.is_active());
        assert_eq!(b1.check(&controller), Ok(active_stamp));
        assert_eq!(drops1.load(Ordering::SeqCst), 0);
        b1.present(&mut controller, frame(active_stamp, 1, app1.key, 2))
            .unwrap();
        assert!(input_binding.check(&controller).is_ok());

        // Stale revision does not disturb pending r2 or active b1.
        assert_eq!(
            controller.reserve_video(active_stamp, 1).unwrap_err(),
            Error::StaleSnapshot
        );

        // Newer reservation r3 supersedes r2; late callback for r2 is rejected without touching r3.
        let r3 = controller.reserve_video(active_stamp, 3).unwrap();
        let app2 = surface(key(2, 2), SurfaceKind::Application);
        let (res_late, drops_late) = DropTracker::pair();
        assert_eq!(
            r2.install(
                &mut controller,
                snapshot(active_stamp, 2, vec![app2], Some(app2.key)),
                res_late,
            )
            .unwrap_err(),
            Error::Refused(Refusal::StaleResponse)
        );
        assert_eq!(drops_late.load(Ordering::SeqCst), 1);
        assert!(b1.is_active());
        assert_eq!(drops1.load(Ordering::SeqCst), 0);

        // Failed install with mismatched revision drops its resource and keeps b1 alive.
        let (res_bad, drops_bad) = DropTracker::pair();
        assert_eq!(
            r3.install(
                &mut controller,
                snapshot(active_stamp, 4, vec![app2], Some(app2.key)),
                res_bad,
            )
            .unwrap_err(),
            Error::StaleSnapshot
        );
        assert_eq!(drops_bad.load(Ordering::SeqCst), 1);
        assert!(b1.is_active());
        assert_eq!(b1.check(&controller), Ok(active_stamp));
        assert_eq!(controller.focused(), Some(app1.key));
        assert_eq!(controller.held_inputs().len(), 1);
        assert_eq!(controller.queued_len(), 1);

        // Valid replacement retires predecessor, drops res1, and releases held/queued input.
        let r4 = controller.reserve_video(active_stamp, 3).unwrap();
        let (res2, drops2) = DropTracker::pair();
        let (b2, weak2, release2) = r4
            .install(
                &mut controller,
                snapshot(active_stamp, 3, vec![app2], Some(app2.key)),
                res2,
            )
            .unwrap();
        assert_eq!(drops1.load(Ordering::SeqCst), 1);
        assert!(weak1.upgrade().is_none());
        assert!(!b1.is_active());
        assert_eq!(
            b1.check(&controller),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(
            b1.present(&mut controller, frame(active_stamp, 1, app1.key, 3)),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(
            release2.released,
            vec![HeldInput::Key {
                surface: app1.key,
                code: 65,
            }]
        );
        assert_eq!(release2.dropped_events, 1);
        assert!(controller.held_inputs().is_empty());
        assert_eq!(controller.queued_len(), 0);
        assert_eq!(controller.session().queued_input_len(), 0);
        assert_eq!(
            controller.dispatch(queued_key),
            Err(Error::Refused(Refusal::StaleInput))
        );
        assert!(!input_binding.is_active());
        assert_eq!(controller.session().presented_frame(), None);
        assert_eq!(controller.queue_key(67, true), Err(Error::NotPresented));

        assert!(b2.is_active());
        assert_eq!(b2.check(&controller), Ok(active_stamp));
        assert!(weak2.upgrade().is_some());
        assert_eq!(drops2.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn check_frame_does_not_mark_presented_and_rejects_out_of_order_frames() {
        let (mut controller, request) = attached(Role::Control, 11);
        let active_stamp = stamp(request, 11);
        let monitor = surface(key(1, 1), SurfaceKind::Monitor);
        let app = surface(key(2, 1), SurfaceKind::Application);

        let r = controller.reserve_video(active_stamp, 1).unwrap();
        let (res, _drops) = DropTracker::pair();
        let (binding, _weak, _) = r
            .install(
                &mut controller,
                snapshot(active_stamp, 1, vec![monitor, app], Some(app.key)),
                res,
            )
            .unwrap();

        assert_eq!(
            binding.check_frame(&controller, frame(active_stamp, 1, app.key, 0)),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.check_frame(&controller, frame(active_stamp, 2, app.key, 1)),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.check_frame(&controller, frame(active_stamp, 1, key(9, 1), 1)),
            Err(Error::UnknownSurface)
        );
        assert_eq!(
            binding.check_frame(
                &controller,
                frame(
                    FrameStamp {
                        generation: 12,
                        ..active_stamp
                    },
                    1,
                    app.key,
                    1,
                ),
            ),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.check_frame(
                &controller,
                frame(
                    FrameStamp {
                        presentation: PresentationId::new(88),
                        ..active_stamp
                    },
                    1,
                    app.key,
                    1,
                ),
            ),
            Err(Error::Refused(Refusal::PresentationMismatch))
        );

        // Fresh check_frame succeeds without marking presented or advancing frame order.
        let frame5 = frame(active_stamp, 1, app.key, 5);
        let frame3 = frame(active_stamp, 1, app.key, 3);
        assert_eq!(binding.check_frame(&controller, frame5), Ok(()));
        assert_eq!(binding.check_frame(&controller, frame5), Ok(()));
        assert_eq!(binding.check_frame(&controller, frame3), Ok(()));
        assert_eq!(controller.session().presented_frame(), None);
        assert_eq!(controller.queue_key(65, true), Err(Error::NotPresented));

        // Presenting commits rev 5; older and duplicate revisions are now refused.
        assert_eq!(binding.present(&mut controller, frame5), Ok(()));
        assert_eq!(controller.session().presented_frame(), Some(active_stamp));
        assert!(controller.queue_key(65, true).is_ok());
        assert_eq!(
            binding.check_frame(&controller, frame5),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.check_frame(&controller, frame3),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.present(&mut controller, frame3),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.present(&mut controller, frame(active_stamp, 1, app.key, 6)),
            Ok(())
        );
        assert_eq!(
            binding.present(&mut controller, frame(active_stamp, 1, monitor.key, 1)),
            Ok(())
        );
    }

    #[test]
    fn reused_surface_ids_are_rejected_and_stop_video_clears_without_detaching() {
        let (mut controller, request) = attached(Role::Control, 12);
        let active_stamp = stamp(request, 12);
        let app1 = surface(key(2, 1), SurfaceKind::Application);

        // An ordinary snapshot's surface cannot be reused by a new authenticated subscription.
        controller
            .apply_snapshot(snapshot(active_stamp, 1, vec![app1], Some(app1.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(active_stamp, 1, app1.key, 1))
            .unwrap();

        let r_reused = controller.reserve_video(active_stamp, 2).unwrap();
        let (res_reused, drops_reused) = DropTracker::pair();
        assert_eq!(
            r_reused
                .install(
                    &mut controller,
                    snapshot(active_stamp, 2, vec![app1], Some(app1.key)),
                    res_reused,
                )
                .unwrap_err(),
            Error::InvalidSnapshot(SurfaceError::DuplicateWindow)
        );
        assert_eq!(drops_reused.load(Ordering::SeqCst), 1);

        // A fresh incarnation installs cleanly and retires the prior ordinary presentation.
        let app2 = surface(key(2, 2), SurfaceKind::Application);
        let r1 = controller.reserve_video(active_stamp, 2).unwrap();
        let (res1, drops1) = DropTracker::pair();
        let (b1, weak1, _) = r1
            .install(
                &mut controller,
                snapshot(active_stamp, 2, vec![app2], Some(app2.key)),
                res1,
            )
            .unwrap();
        b1.present(&mut controller, frame(active_stamp, 2, app2.key, 1))
            .unwrap();
        let held = controller.queue_key(70, true).unwrap();
        controller.dispatch(held).unwrap();
        let _queued = controller.queue_key(71, true).unwrap();

        // Reusing app2 on a replacement subscription is rejected while keeping b1 intact.
        let r_dup = controller.reserve_video(active_stamp, 3).unwrap();
        let (res_dup, drops_dup) = DropTracker::pair();
        assert_eq!(
            r_dup
                .install(
                    &mut controller,
                    snapshot(active_stamp, 3, vec![app2], Some(app2.key)),
                    res_dup,
                )
                .unwrap_err(),
            Error::InvalidSnapshot(SurfaceError::DuplicateWindow)
        );
        assert_eq!(drops_dup.load(Ordering::SeqCst), 1);
        assert!(b1.is_active());
        assert_eq!(drops1.load(Ordering::SeqCst), 0);

        // Pending reservation + active binding + input are cleared by stop_video without detaching.
        let r_pending = controller.reserve_video(active_stamp, 3).unwrap();
        let stopped = controller.stop_video();
        assert_eq!(controller.session().phase(), Phase::Attached);
        assert_eq!(drops1.load(Ordering::SeqCst), 1);
        assert!(weak1.upgrade().is_none());
        assert!(!b1.is_active());
        assert_eq!(
            b1.check(&controller),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert!(controller.snapshot().is_none());
        assert_eq!(controller.focused(), None);
        assert_eq!(controller.session().presented_frame(), None);
        assert_eq!(
            stopped.released,
            vec![HeldInput::Key {
                surface: app2.key,
                code: 70,
            }]
        );
        assert_eq!(stopped.dropped_events, 1);

        let app3 = surface(key(2, 3), SurfaceKind::Application);
        let (res_pending, drops_pending) = DropTracker::pair();
        assert_eq!(
            r_pending
                .install(
                    &mut controller,
                    snapshot(active_stamp, 3, vec![app3], Some(app3.key)),
                    res_pending,
                )
                .unwrap_err(),
            Error::Refused(Refusal::StaleResponse)
        );
        assert_eq!(drops_pending.load(Ordering::SeqCst), 1);

        // Revision floor and seen surface history survive stop_video within the same attachment.
        assert_eq!(
            controller.reserve_video(active_stamp, 2).unwrap_err(),
            Error::StaleSnapshot
        );
        let r_old_key = controller.reserve_video(active_stamp, 3).unwrap();
        let (res_old, _) = DropTracker::pair();
        assert_eq!(
            r_old_key
                .install(
                    &mut controller,
                    snapshot(active_stamp, 3, vec![app2], Some(app2.key)),
                    res_old,
                )
                .unwrap_err(),
            Error::InvalidSnapshot(SurfaceError::DuplicateWindow)
        );
        let r_new = controller.reserve_video(active_stamp, 3).unwrap();
        let (res_new, _) = DropTracker::pair();
        let (b2, _weak2, _) = r_new
            .install(
                &mut controller,
                snapshot(active_stamp, 3, vec![app3], Some(app3.key)),
                res_new,
            )
            .unwrap();
        assert_eq!(b2.check(&controller), Ok(active_stamp));
    }

    #[test]
    fn foreign_controller_isolation_and_external_snapshot_replacement() {
        let (mut first, req_a) = attached(Role::Control, 15);
        let (mut second, req_b) = attached(Role::Control, 15);
        let stamp_a = stamp(req_a, 15);
        let stamp_b = stamp(req_b, 15);
        assert_eq!(stamp_a, stamp_b);

        let app = surface(key(2, 1), SurfaceKind::Application);
        let snap = snapshot(stamp_a, 1, vec![app], Some(app.key));

        let ra = first.reserve_video(stamp_a, 1).unwrap();
        let rb = second.reserve_video(stamp_b, 1).unwrap();

        // Reservation from `first` cannot install on `second`, and leaves `rb` untouched.
        let (res_wrong, drops_wrong) = DropTracker::pair();
        assert_eq!(
            ra.install(&mut second, snap.clone(), res_wrong)
                .unwrap_err(),
            Error::Refused(Refusal::StaleResponse)
        );
        assert_eq!(drops_wrong.load(Ordering::SeqCst), 1);

        let ra2 = first.reserve_video(stamp_a, 1).unwrap();
        let (res_a, drops_a) = DropTracker::pair();
        let (bind_a, weak_a, _) = ra2.install(&mut first, snap.clone(), res_a).unwrap();
        let (res_b, drops_b) = DropTracker::pair();
        let (bind_b, weak_b, _) = rb.install(&mut second, snap, res_b).unwrap();

        // Numerically identical snapshots still cannot cross-check or cross-present.
        let f1 = frame(stamp_a, 1, app.key, 1);
        assert_eq!(
            bind_a.check(&second),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(
            bind_a.check_frame(&second, f1),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(
            bind_a.present(&mut second, f1),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(second.session().presented_frame(), None);
        assert!(bind_b.check(&second).is_ok());
        assert!(weak_a.upgrade().is_some() && weak_b.upgrade().is_some());
        assert_eq!(drops_a.load(Ordering::SeqCst), 0);
        assert_eq!(drops_b.load(Ordering::SeqCst), 0);

        // Failed external apply_snapshot leaves active video binding and resources intact.
        bind_a.present(&mut first, f1).unwrap();
        let held = first.queue_key(65, true).unwrap();
        first.dispatch(held).unwrap();
        assert_eq!(
            first.apply_snapshot(snapshot(stamp_a, 1, vec![app], Some(app.key))),
            Err(Error::StaleSnapshot)
        );
        assert!(bind_a.is_active());
        assert_eq!(drops_a.load(Ordering::SeqCst), 0);

        // Successful external apply_snapshot immediately drops resources and retires old video.
        let replacement_report = first
            .apply_snapshot(snapshot(stamp_a, 2, vec![app], Some(app.key)))
            .unwrap();
        assert_eq!(drops_a.load(Ordering::SeqCst), 1);
        assert!(weak_a.upgrade().is_none());
        assert!(!bind_a.is_active());
        assert_eq!(
            bind_a.check(&first),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(
            replacement_report.released,
            vec![HeldInput::Key {
                surface: app.key,
                code: 65,
            }]
        );
        assert_eq!(first.session().presented_frame(), None);
        assert_eq!(first.queue_key(66, true), Err(Error::NotPresented));
        // Second controller remains unaffected.
        assert!(bind_b.is_active());
        assert_eq!(drops_b.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn binding_drop_orphans_surfaces_and_controller_drop_releases_resources() {
        let (mut controller, request) = attached(Role::Control, 20);
        let active_stamp = stamp(request, 20);
        let app1 = surface(key(2, 1), SurfaceKind::Application);
        let view = ViewSize {
            width: 1920,
            height: 1080,
        };

        let r1 = controller.reserve_video(active_stamp, 1).unwrap();
        let (res1, drops1) = DropTracker::pair();
        let (b1, weak1, _) = r1
            .install(
                &mut controller,
                snapshot(active_stamp, 1, vec![app1], Some(app1.key)),
                res1,
            )
            .unwrap();
        b1.present(&mut controller, frame(active_stamp, 1, app1.key, 1))
            .unwrap();

        // Only receipts from this actual video lease may update these surfaces.
        assert!(
            controller
                .accept_surface_frame(frame(active_stamp, 1, app1.key, 2))
                .is_err()
        );
        let clipboard = controller.begin_clipboard(active_stamp).unwrap();
        let audio = controller
            .begin_audio(active_stamp, crate::workstation::AudioDirection::Playback)
            .unwrap();
        let clip_stream = clipboard.retain_stream(controller.session(), ()).unwrap();
        let audio_stream = audio.retain_stream(controller.session(), ()).unwrap();
        let mic = controller
            .begin_audio(active_stamp, crate::workstation::AudioDirection::Microphone)
            .unwrap();
        let (file, _) = controller.session().begin_file(active_stamp, ()).unwrap();
        let input_binding = controller.begin_input(app1.key).unwrap();
        let held_key = controller.queue_key(65, true).unwrap();
        controller.dispatch(held_key).unwrap();
        let queued_key = controller.queue_key(66, true).unwrap();

        // Dropping the binding while the controller lives drops resources immediately
        // and blocks all new input, dispatch, InputBinding, and frame acceptance.
        let in_flight = b1.lease.clone();
        drop(b1);
        assert!(!in_flight.is_live());
        assert!(controller.session().presented_frame().is_none());
        assert!(controller.begin_clipboard(active_stamp).is_err());
        assert!(
            controller
                .begin_audio(active_stamp, AudioDirection::Playback)
                .is_err()
        );
        drop(in_flight);
        assert!(controller.session().presented_frame().is_none());
        assert!(controller.session().snapshot().presented.is_none());
        assert!(controller.begin_clipboard(active_stamp).is_err());
        assert!(clipboard.check(controller.session()).is_err());
        assert!(audio.check(controller.session()).is_err());
        assert!(!audio.is_active());
        assert!(!mic.is_active());
        assert!(clip_stream.upgrade().is_none());
        assert!(audio_stream.upgrade().is_none());
        assert!(mic.retain_stream(controller.session(), ()).is_err());
        assert!(file.check(controller.session()).is_err());
        assert_eq!(drops1.load(Ordering::SeqCst), 1);
        assert!(weak1.upgrade().is_none());
        assert_eq!(controller.queue_key(67, true), Err(Error::NotPresented));
        assert_eq!(
            controller.queue_pointer(app1.key, view, 100.0, 100.0, PointerAction::Move),
            Err(Error::NotPresented)
        );
        assert_eq!(
            controller.queue_action(app1.key, WindowAction::Minimize),
            Err(Error::NotPresented)
        );
        assert_eq!(
            input_binding.check(&controller),
            Err(InputBindingError::Stale)
        );
        assert_eq!(
            input_binding.dispatch(&mut controller, queued_key, |ev, _| Ok::<_, ()>(ev)),
            Err(DispatchError::Policy(InputBindingError::Stale))
        );
        assert_eq!(controller.queued_len(), 1);
        assert_eq!(controller.dispatch(queued_key), Err(Error::NotPresented));
        assert_eq!(controller.queued_len(), 0);
        assert_eq!(
            controller.begin_input(app1.key).err(),
            Some(InputBindingError::Stale)
        );
        assert_eq!(
            controller.accept_surface_frame(frame(active_stamp, 1, app1.key, 2)),
            Err(Error::Refused(Refusal::StaleFrame))
        );

        // Installing a fresh subscription clears orphan state and releases held input.
        let app2 = surface(key(2, 2), SurfaceKind::Application);
        let r2 = controller.reserve_video(active_stamp, 2).unwrap();
        let (res2, drops2) = DropTracker::pair();
        let (b2, weak2, release) = r2
            .install(
                &mut controller,
                snapshot(active_stamp, 2, vec![app2], Some(app2.key)),
                res2,
            )
            .unwrap();
        assert_eq!(
            release.released,
            vec![HeldInput::Key {
                surface: app1.key,
                code: 65,
            }]
        );
        b2.present(&mut controller, frame(active_stamp, 2, app2.key, 1))
            .unwrap();
        assert!(controller.queue_key(68, true).is_ok());

        // Dropping the controller while the binding lives drops resources immediately.
        drop(controller);
        assert_eq!(drops2.load(Ordering::SeqCst), 1);
        assert!(weak2.upgrade().is_none());
        assert!(!b2.is_active());
    }

    #[test]
    fn viewer_can_subscribe_and_present_without_control_privileges() {
        let (mut viewer, request) = attached(Role::Viewer, 30);
        let active_stamp = stamp(request, 30);
        let app1 = surface(key(2, 1), SurfaceKind::Application);
        let app2 = surface(key(2, 2), SurfaceKind::Application);

        let r1 = viewer.reserve_video(active_stamp, 1).unwrap();
        let (res1, drops1) = DropTracker::pair();
        let (b1, weak1, _) = r1
            .install(
                &mut viewer,
                snapshot(active_stamp, 1, vec![app1], Some(app1.key)),
                res1,
            )
            .unwrap();
        assert_eq!(b1.check(&viewer), Ok(active_stamp));
        assert_eq!(
            b1.check_frame(&viewer, frame(active_stamp, 1, app1.key, 1)),
            Ok(())
        );
        assert_eq!(viewer.session().presented_frame(), None);
        b1.present(&mut viewer, frame(active_stamp, 1, app1.key, 1))
            .unwrap();
        assert_eq!(viewer.session().presented_frame(), Some(active_stamp));

        // Viewer never gains input, audio, clipboard, or desktop fallback privileges.
        assert_eq!(
            viewer.queue_key(65, true),
            Err(Error::Refused(Refusal::NotOwner))
        );
        assert_eq!(
            viewer.queue_action(app1.key, WindowAction::Close),
            Err(Error::Refused(Refusal::NotOwner))
        );
        assert_eq!(
            viewer.begin_input(app1.key).err(),
            Some(InputBindingError::Denied)
        );
        assert_eq!(
            viewer
                .begin_audio(active_stamp, AudioDirection::Playback)
                .err(),
            Some(Refusal::NotOwner)
        );
        assert_eq!(
            viewer.begin_clipboard(active_stamp).err(),
            Some(Refusal::NotOwner)
        );
        assert!(!viewer.may_fallback_to_desktop());

        // Viewer can still replace its subscription and release old resources promptly.
        let r2 = viewer.reserve_video(active_stamp, 2).unwrap();
        let (res2, drops2) = DropTracker::pair();
        let (b2, weak2, _) = r2
            .install(
                &mut viewer,
                snapshot(active_stamp, 2, vec![app2], Some(app2.key)),
                res2,
            )
            .unwrap();
        assert_eq!(drops1.load(Ordering::SeqCst), 1);
        assert!(weak1.upgrade().is_none());
        assert!(!b1.is_active());
        assert!(weak2.upgrade().is_some());
        b2.present(&mut viewer, frame(active_stamp, 2, app2.key, 1))
            .unwrap();
        viewer.stop_video();
        assert_eq!(drops2.load(Ordering::SeqCst), 1);
        assert!(weak2.upgrade().is_none());
        assert_eq!(viewer.session().phase(), Phase::Attached);
    }

    #[test]
    fn lifecycle_teardown_and_loss_drop_resources_and_invalidate_pending() {
        for case in 0..11 {
            let (mut controller, request) = attached(Role::Control, 40);
            let active_stamp = stamp(request, 40);
            let app1 = surface(key(2, 1), SurfaceKind::Application);
            let app2 = surface(key(2, 2), SurfaceKind::Application);

            let r1 = controller.reserve_video(active_stamp, 1).unwrap();
            let (res1, drops1) = DropTracker::pair();
            let (b1, weak1, _) = r1
                .install(
                    &mut controller,
                    snapshot(active_stamp, 1, vec![app1], Some(app1.key)),
                    res1,
                )
                .unwrap();
            b1.present(&mut controller, frame(active_stamp, 1, app1.key, 1))
                .unwrap();
            let pending = controller.reserve_video(active_stamp, 2).unwrap();

            match case {
                0 => {
                    controller.handoff(40, request.selection_revision).unwrap();
                }
                1 => {
                    controller.lose(LossReason::IsolationLost);
                }
                2 => {
                    controller.lose(LossReason::IdentityChanged);
                }
                3 => {
                    controller.lose(LossReason::Revoked);
                }
                4 => {
                    controller.lose(LossReason::BoundaryUnverified);
                }
                5 => {
                    controller.connection_lost();
                }
                6 => {
                    controller.disconnect();
                }
                7 => {
                    controller.host_ended();
                }
                8 => {
                    controller.begin_attach(request.scope).unwrap();
                }
                9 => {
                    controller.negotiate(WorkOffer::UnsupportedConfiguration);
                }
                _ => {
                    controller.negotiate(WorkOffer::Unavailable);
                }
            }

            assert_eq!(drops1.load(Ordering::SeqCst), 1, "case {case}");
            assert!(weak1.upgrade().is_none(), "case {case}");
            assert!(!b1.is_active(), "case {case}");
            assert_eq!(
                b1.check(&controller),
                Err(Error::Refused(Refusal::StaleResponse)),
                "case {case}"
            );
            assert_eq!(
                b1.present(&mut controller, frame(active_stamp, 1, app1.key, 2)),
                Err(Error::Refused(Refusal::StaleResponse)),
                "case {case}"
            );

            let (res2, drops2) = DropTracker::pair();
            assert_eq!(
                pending
                    .install(
                        &mut controller,
                        snapshot(active_stamp, 2, vec![app2], Some(app2.key)),
                        res2,
                    )
                    .unwrap_err(),
                Error::Refused(Refusal::StaleResponse),
                "case {case}"
            );
            assert_eq!(drops2.load(Ordering::SeqCst), 1, "case {case}");
        }

        // Reattaching starts a fresh attachment where revision 1 and fresh keys are accepted.
        let (mut controller, request) = attached(Role::Control, 41);
        let first_stamp = stamp(request, 41);
        let app = surface(key(2, 1), SurfaceKind::Application);
        let r1 = controller.reserve_video(first_stamp, 1).unwrap();
        let (res1, drops1) = DropTracker::pair();
        let (b1, _weak1, _) = r1
            .install(
                &mut controller,
                snapshot(first_stamp, 1, vec![app], Some(app.key)),
                res1,
            )
            .unwrap();
        let begin = controller.begin_attach(request.scope).unwrap();
        assert_eq!(drops1.load(Ordering::SeqCst), 1);
        assert!(!b1.is_active());
        controller
            .receive_attachment(AttachmentResponse {
                request: begin.request.request,
                selection_revision: begin.request.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation: 42,
                    isolation_verified: true,
                    scope: request.scope,
                },
            })
            .unwrap();
        let next_stamp = stamp(begin.request, 42);
        let r2 = controller.reserve_video(next_stamp, 1).unwrap();
        let (res2, _) = DropTracker::pair();
        let (b2, weak2, _) = r2
            .install(
                &mut controller,
                snapshot(next_stamp, 1, vec![app], Some(app.key)),
                res2,
            )
            .unwrap();
        assert_eq!(b2.check(&controller), Ok(next_stamp));
        assert!(weak2.upgrade().is_some());
    }

    #[test]
    fn reservation_check_is_nonmutating_and_preserves_active_subscription() {
        let (mut controller, request) = attached(Role::Control, 51);
        let active_stamp = stamp(request, 51);
        let app = surface(key(2, 1), SurfaceKind::Application);

        let r1 = controller.reserve_video(active_stamp, 1).unwrap();
        assert_eq!(r1.check(&controller), Ok(()));
        let (res1, drops1) = DropTracker::pair();
        let (b1, _weak1, _) = r1
            .install(
                &mut controller,
                snapshot(active_stamp, 1, vec![app], Some(app.key)),
                res1,
            )
            .unwrap();
        b1.present(&mut controller, frame(active_stamp, 1, app.key, 1))
            .unwrap();

        // Installing the first reservation consumed it. Its binding stays
        // usable while a replacement is pending.
        let r2 = controller.reserve_video(active_stamp, 2).unwrap();
        assert_eq!(b1.check(&controller), Ok(active_stamp));
        assert_eq!(r2.check(&controller), Ok(()));
        assert!(b1.is_active());
        assert_eq!(drops1.load(Ordering::SeqCst), 0);
        b1.present(&mut controller, frame(active_stamp, 1, app.key, 2))
            .unwrap();

        // A newer reservation for the same revision supersedes the pending one.
        let r3 = controller.reserve_video(active_stamp, 2).unwrap();
        assert_eq!(
            r2.check(&controller),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        assert_eq!(r3.check(&controller), Ok(()));
        assert!(b1.is_active());
        b1.present(&mut controller, frame(active_stamp, 1, app.key, 3))
            .unwrap();

        // Foreign controllers cannot validate a reservation and keep their own state.
        let (mut other, other_request) = attached(Role::Control, 51);
        assert_eq!(
            r3.check(&other),
            Err(Error::Refused(Refusal::StaleResponse))
        );
        let other_stamp = stamp(other_request, 51);
        let _other_pending = other.reserve_video(other_stamp, 1).unwrap();
        assert_eq!(r3.check(&controller), Ok(()));
        assert!(b1.is_active());

        // A dropped pinned transport blocks the reservation and active frame
        // access before the delayed controller_lost callback runs.
        let connection = Arc::new(());
        let weak = Arc::downgrade(&connection);
        controller
            .session()
            .pin_video_transport(active_stamp, weak.clone(), |_| true)
            .unwrap();
        assert_eq!(r3.check(&controller), Ok(()));
        drop(connection);
        assert_eq!(
            r3.check(&controller),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            b1.check(&controller),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            b1.present(&mut controller, frame(active_stamp, 1, app.key, 4)),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(controller.session().presented_frame(), None);
        assert!(b1.is_active());
        assert_eq!(drops1.load(Ordering::SeqCst), 0);

        // The delayed close callback still retires that exact connection.
        let _ = controller.controller_lost(&weak);
        assert!(!b1.is_active());
        assert_eq!(drops1.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropped_transport_blocks_viewer_video_before_first_frame() {
        let (mut controller, request) = attached(Role::Viewer, 52);
        let active_stamp = stamp(request, 52);
        let connection = Arc::new(());
        let weak = Arc::downgrade(&connection);
        controller
            .session()
            .pin_video_transport(active_stamp, weak.clone(), |_| true)
            .unwrap();

        // Another connection cannot replace the pinned transport.
        let other = Arc::new(());
        assert_eq!(
            controller
                .session()
                .pin_video_transport(active_stamp, Arc::downgrade(&other), |_| true),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(
            controller
                .session()
                .pin_video_transport(active_stamp, weak.clone(), |_| false),
            Err(Refusal::StaleResponse)
        );

        let app = surface(key(2, 1), SurfaceKind::Application);
        let reservation = controller.reserve_video(active_stamp, 1).unwrap();
        let (resources, _drops) = DropTracker::pair();
        let (binding, _weak, _) = reservation
            .install(
                &mut controller,
                snapshot(active_stamp, 1, vec![app], Some(app.key)),
                resources,
            )
            .unwrap();
        // The picture has reached the renderer but has not been presented yet.
        let first = frame(active_stamp, 1, app.key, 1);
        binding.check_frame(&controller, first).unwrap();
        assert!(controller.session().presented_frame().is_none());
        drop(connection);
        assert_eq!(
            binding.check(&controller),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert_eq!(
            binding.present(&mut controller, first),
            Err(Error::Refused(Refusal::StaleFrame))
        );
        assert!(controller.session().presented_frame().is_none());
        let _ = controller.controller_lost(&weak);
        assert!(!binding.is_active());
    }
}
