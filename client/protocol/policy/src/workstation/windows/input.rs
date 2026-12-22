//! Local consent bindings for focused Work window input on [`WindowController`].
//!
//! Each binding is weakly scoped to one local [`WindowController`] instance, one
//! focused presented [`SurfaceKey`], and one exact [`FrameStamp`]. It carries no
//! wire format or OS input handle. Rebinding, focus changes, surface identity or
//! geometry changes, emergency release, handoff, loss, or reattachment
//! permanently invalidate older bindings, even when the frame stamp repeats.

use super::{Error, QueuedEvent, Rect, SurfaceKey, WindowController};
use crate::workstation::{FrameStamp, InputId, Refusal};
use std::sync::{Arc, Weak};

// Only the WindowController holds a strong reference to this consent.
#[derive(Debug)]
pub(super) struct InputConsent {
    pub(super) surface: SurfaceKey,
}

/// Policy-level refusal for a local Work window input binding or dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputBindingError {
    /// Caller is not the active `Control` owner (for example a `Viewer`).
    Denied,
    /// Target surface is blocked by a modal dialog or is not the focused window.
    WrongFocus,
    /// Session, attachment, binding, presented surface, or input token is stale.
    Stale,
    /// Preexisting queued/held input exists at bind time, or dispatch is out of order.
    Conflict,
}

/// Outcome failure when dispatching a queued event through an [`InputBinding`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchError<E> {
    Policy(InputBindingError),
    Event(E),
}

/// Validated metadata for the currently bound, focused, presented window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundSurface {
    pub stamp: FrameStamp,
    pub surface: SurfaceKey,
    pub picture: u64,
    pub bounds: Rect,
}

/// Weak local consent token scoped to one [`WindowController`], one focused
/// presented [`SurfaceKey`], and one exact [`FrameStamp`].
pub struct InputBinding {
    local: Weak<InputConsent>,
    stamp: FrameStamp,
    surface: SurfaceKey,
    first_picture: u64,
}

const fn map_owner_error(error: Error) -> InputBindingError {
    match error {
        Error::Refused(Refusal::NotOwner) => InputBindingError::Denied,
        _ => InputBindingError::Stale,
    }
}

const fn map_dispatch_error(error: Error) -> InputBindingError {
    match error {
        Error::Refused(Refusal::NotOwner) => InputBindingError::Denied,
        Error::ModalBlocked => InputBindingError::WrongFocus,
        Error::InvalidAction => InputBindingError::Conflict,
        _ => InputBindingError::Stale,
    }
}

impl InputBinding {
    pub const fn stamp(&self) -> FrameStamp {
        self.stamp
    }

    pub const fn surface(&self) -> SurfaceKey {
        self.surface
    }

    pub const fn first_picture(&self) -> u64 {
        self.first_picture
    }

    pub fn is_active(&self) -> bool {
        self.local.strong_count() > 0
    }

    fn matches(&self, controller: &WindowController) -> bool {
        controller
            .input
            .as_ref()
            .is_some_and(|active| self.local.ptr_eq(&Arc::downgrade(active)))
    }

    /// Verify that this exact binding is still active on `controller` for the
    /// same owner, stamp, focused surface, and a non-regressing presented frame.
    pub fn check(&self, controller: &WindowController) -> Result<BoundSurface, InputBindingError> {
        if !self.matches(controller) {
            return Err(InputBindingError::Stale);
        }
        controller.ensure_owner().map_err(map_owner_error)?;
        let surface = controller
            .surface(self.surface)
            .map_err(|_| InputBindingError::Stale)?;
        let snapshot = controller
            .snapshot
            .as_ref()
            .ok_or(InputBindingError::Stale)?;
        if snapshot.route_focus(self.surface) != Ok(self.surface)
            || controller.focused != Some(self.surface)
        {
            return Err(InputBindingError::Stale);
        }
        let active = controller.active_stamp().ok_or(InputBindingError::Stale)?;
        if active != self.stamp {
            return Err(InputBindingError::Stale);
        }
        let frame = controller
            .frames
            .get(&self.surface)
            .ok_or(InputBindingError::Stale)?;
        if frame.stamp != self.stamp || frame.revision < self.first_picture || frame.revision == 0 {
            return Err(InputBindingError::Stale);
        }
        Ok(BoundSurface {
            stamp: self.stamp,
            surface: self.surface,
            picture: frame.revision,
            bounds: surface.bounds,
        })
    }

    /// Like [`Self::check`], and also refuses preexisting queued or held input
    /// so a new route cannot inherit unmatched keys or actions.
    pub fn check_clean(
        &self,
        controller: &WindowController,
    ) -> Result<BoundSurface, InputBindingError> {
        let bound = self.check(controller)?;
        if !controller.queued.is_empty()
            || !controller.held.is_empty()
            || controller.session.queued_input_len() > 0
        {
            return Err(InputBindingError::Conflict);
        }
        Ok(bound)
    }

    /// Validate and consume one queued event in order through
    /// [`WindowController::dispatch`]. Out-of-order tokens stay queued; stale
    /// bindings never touch `controller`; rejected head events are discarded
    /// without recording phantom held state.
    pub fn dispatch<T, E>(
        &self,
        controller: &mut WindowController,
        id: InputId,
        validate: impl FnOnce(QueuedEvent, BoundSurface) -> Result<T, E>,
    ) -> Result<(BoundSurface, T), DispatchError<E>> {
        let bound = self.check(controller).map_err(DispatchError::Policy)?;
        let Some(&queued_event) = controller.queued.get(&id) else {
            return Err(DispatchError::Policy(InputBindingError::Stale));
        };
        if controller
            .queued
            .first_key_value()
            .is_some_and(|(&first, _)| first != id)
        {
            return Err(DispatchError::Policy(InputBindingError::Conflict));
        }
        let validated = match validate(queued_event, bound) {
            Ok(validated) => validated,
            Err(error) => {
                controller.queued.remove(&id);
                let _ = controller.session.dispatch_input(id);
                return Err(DispatchError::Event(error));
            }
        };
        let dispatched = controller
            .dispatch(id)
            .map_err(|error| DispatchError::Policy(map_dispatch_error(error)))?;
        debug_assert_eq!(dispatched, queued_event);
        Ok((bound, validated))
    }

    /// Unconditionally perform local emergency release when this binding is
    /// still active on `controller`, returning the latest presented picture
    /// revision. Returns `None` without touching `controller` when stale.
    pub fn release(&self, controller: &mut WindowController) -> Option<u64> {
        if !self.matches(controller) {
            return None;
        }
        let picture = controller
            .frames
            .get(&self.surface)
            .map(|frame| frame.revision)
            .filter(|&rev| rev >= self.first_picture)
            .unwrap_or(self.first_picture);
        controller.emergency_release();
        Some(picture)
    }
}

impl WindowController {
    /// Begin local Work window input consent for the focused, presented surface.
    ///
    /// Rejects viewers, unfocused or unpresented surfaces, and preexisting
    /// queued or held inputs so a new route cannot inherit unmatched keys.
    /// Rebinding permanently invalidates any prior binding even for the same
    /// stamp and surface.
    pub fn begin_input(&mut self, surface: SurfaceKey) -> Result<InputBinding, InputBindingError> {
        self.ensure_owner().map_err(map_owner_error)?;
        self.surface(surface)
            .map_err(|_| InputBindingError::Stale)?;
        let snapshot = self.snapshot.as_ref().ok_or(InputBindingError::Stale)?;
        if snapshot.route_focus(surface) != Ok(surface) || self.focused != Some(surface) {
            return Err(InputBindingError::WrongFocus);
        }
        let active = self.active_stamp().ok_or(InputBindingError::Stale)?;
        let frame = self.frames.get(&surface).ok_or(InputBindingError::Stale)?;
        if frame.stamp != active || frame.revision == 0 {
            return Err(InputBindingError::Stale);
        }
        if !self.queued.is_empty() || !self.held.is_empty() || self.session.queued_input_len() > 0 {
            return Err(InputBindingError::Conflict);
        }
        let consent = self.input.insert(Arc::new(InputConsent { surface }));
        Ok(InputBinding {
            local: Arc::downgrade(consent),
            stamp: active,
            surface,
            first_picture: frame.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AttachRequest, AttachmentResponse, AttachmentResult, LossReason, PresentationId, Role,
        Scope, WorkOffer,
        windows::{
            Incarnation, PointerAction, Surface, SurfaceFrame, SurfaceKind, SurfacePoint,
            SurfaceSnapshot, ViewSize, WindowAction, WindowId,
        },
    };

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
        snapshot_revision: u64,
        surface: SurfaceKey,
        revision: u64,
    ) -> SurfaceFrame {
        SurfaceFrame {
            stamp: stamp(request, generation),
            snapshot_revision,
            surface,
            revision,
        }
    }

    fn presented_pair(generation: u64) -> (WindowController, AttachRequest, Surface, Surface) {
        let (mut controller, request) = attached(Role::Control, generation);
        let monitor = surface(key(1, 1), SurfaceKind::Monitor, None);
        let app = surface(key(2, 1), SurfaceKind::Application, None);
        controller
            .apply_snapshot(snapshot(
                request,
                generation,
                1,
                vec![monitor, app],
                Some(app.key),
            ))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, generation, 1, monitor.key, 1))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, generation, 1, app.key, 3))
            .unwrap();
        (controller, request, monitor, app)
    }

    #[test]
    fn binding_requires_focused_presented_owner_and_clean_input_state() {
        let (mut viewer, viewer_req) = attached(Role::Viewer, 5);
        let app = surface(key(2, 1), SurfaceKind::Application, None);
        viewer
            .apply_snapshot(snapshot(viewer_req, 5, 1, vec![app], Some(app.key)))
            .unwrap();
        viewer
            .accept_surface_frame(frame(viewer_req, 5, 1, app.key, 1))
            .unwrap();
        assert_eq!(
            viewer.begin_input(app.key).err(),
            Some(InputBindingError::Denied)
        );

        let (mut controller, request) = attached(Role::Control, 5);
        let monitor = surface(key(1, 1), SurfaceKind::Monitor, None);
        let dialog = Surface {
            modal: true,
            ..surface(key(3, 1), SurfaceKind::Dialog, Some(app.key))
        };
        assert_eq!(
            controller.begin_input(app.key).err(),
            Some(InputBindingError::Stale)
        );

        controller
            .apply_snapshot(snapshot(
                request,
                5,
                1,
                vec![monitor, app, dialog],
                Some(app.key),
            ))
            .unwrap();
        assert_eq!(
            controller.begin_input(app.key).err(),
            Some(InputBindingError::WrongFocus)
        );
        assert_eq!(
            controller.begin_input(dialog.key).err(),
            Some(InputBindingError::Stale)
        );
        assert_eq!(
            controller.begin_input(key(2, 2)).err(),
            Some(InputBindingError::Stale)
        );

        controller
            .accept_surface_frame(frame(request, 5, 1, dialog.key, 4))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 5, 1, monitor.key, 2))
            .unwrap();
        assert_eq!(
            controller.begin_input(monitor.key).err(),
            Some(InputBindingError::WrongFocus)
        );

        // Preexisting queued key, held key, and queued action all block binding.
        let key_id = controller.queue_key(0x04, true).unwrap();
        assert_eq!(
            controller.begin_input(dialog.key).err(),
            Some(InputBindingError::Conflict)
        );
        controller.dispatch(key_id).unwrap();
        assert_eq!(
            controller.begin_input(dialog.key).err(),
            Some(InputBindingError::Conflict)
        );
        controller.emergency_release();
        let _action_id = controller
            .queue_action(dialog.key, WindowAction::Close)
            .unwrap();
        assert_eq!(
            controller.begin_input(dialog.key).err(),
            Some(InputBindingError::Conflict)
        );
        controller.emergency_release();

        let binding = controller.begin_input(dialog.key).unwrap();
        assert_eq!(binding.first_picture(), 4);
        assert_eq!(binding.surface(), dialog.key);
        assert!(binding.is_active());
        let bound = binding.check_clean(&controller).unwrap();
        assert_eq!(bound.picture, 4);

        // Queueing before accept fails check_clean without disturbing active binding.
        let _queued = controller.queue_key(0x04, true).unwrap();
        assert_eq!(
            binding.check_clean(&controller),
            Err(InputBindingError::Conflict)
        );
        assert!(binding.check(&controller).is_ok());
    }

    #[test]
    fn focus_geometry_identity_rebind_emergency_and_lifecycle_invalidate_binding() {
        // Focus change and return with the exact same stamp still invalidates.
        let (mut controller, request, monitor, app) = presented_pair(10);
        let binding = controller.begin_input(app.key).unwrap();
        controller.focus_surface(monitor.key).unwrap();
        controller.focus_surface(app.key).unwrap();
        assert!(!binding.is_active());
        assert_eq!(binding.check(&controller), Err(InputBindingError::Stale));

        // Emergency release with same stamp and focus still invalidates.
        let binding = controller.begin_input(app.key).unwrap();
        controller.emergency_release();
        assert!(!binding.is_active());
        assert_eq!(binding.check(&controller), Err(InputBindingError::Stale));

        // Rebinding on the same surface and stamp invalidates the prior binding,
        // while a failed begin_input leaves the active binding intact.
        let first = controller.begin_input(app.key).unwrap();
        assert_eq!(
            controller.begin_input(monitor.key).err(),
            Some(InputBindingError::WrongFocus)
        );
        assert!(first.is_active());
        let second = controller.begin_input(app.key).unwrap();
        assert!(!first.is_active());
        assert!(second.is_active());
        assert_eq!(first.check(&controller), Err(InputBindingError::Stale));
        assert!(second.check(&controller).is_ok());

        // Geometry change invalidates permanently even after a fresh frame arrives.
        let mut resized = app;
        resized.bounds.width -= 16;
        controller
            .apply_snapshot(snapshot(
                request,
                10,
                2,
                vec![monitor, resized],
                Some(resized.key),
            ))
            .unwrap();
        assert!(!second.is_active());
        controller
            .accept_surface_frame(frame(request, 10, 2, resized.key, 4))
            .unwrap();
        assert_eq!(second.check(&controller), Err(InputBindingError::Stale));

        // Incarnation change invalidates permanently even after a fresh frame arrives.
        let third = controller.begin_input(resized.key).unwrap();
        let reincarnated = surface(key(2, 2), SurfaceKind::Application, None);
        controller
            .apply_snapshot(snapshot(
                request,
                10,
                3,
                vec![monitor, reincarnated],
                Some(reincarnated.key),
            ))
            .unwrap();
        controller
            .accept_surface_frame(frame(request, 10, 3, reincarnated.key, 5))
            .unwrap();
        assert!(!third.is_active());
        assert_eq!(third.check(&controller), Err(InputBindingError::Stale));

        // Handoff, loss, connection_lost, disconnect, host_ended, reattach, unsupported offer.
        for case in 0..7 {
            let (mut c, req, _, app) = presented_pair(10);
            let b = c.begin_input(app.key).unwrap();
            match case {
                0 => {
                    c.handoff(10, req.selection_revision).unwrap();
                }
                1 => {
                    c.lose(LossReason::IsolationLost);
                }
                2 => {
                    c.connection_lost();
                }
                3 => {
                    c.disconnect();
                }
                4 => {
                    c.host_ended();
                }
                5 => {
                    c.begin_attach(req.scope).unwrap();
                }
                _ => {
                    c.negotiate(WorkOffer::UnsupportedConfiguration);
                }
            }
            assert!(!b.is_active(), "case {case}");
            assert_eq!(b.check(&c), Err(InputBindingError::Stale), "case {case}");
        }
    }

    #[test]
    fn foreign_controller_and_invalid_head_or_out_of_order_do_not_corrupt_state() {
        let (mut first, _, _, app_a) = presented_pair(11);
        let (mut second, _, _, app_b) = presented_pair(11);
        let bind_a = first.begin_input(app_a.key).unwrap();
        let bind_b = second.begin_input(app_b.key).unwrap();

        let id_b = second.queue_key(0x04, true).unwrap();
        assert_eq!(
            bind_a.dispatch(&mut second, id_b, |ev, _| Ok::<_, ()>(ev)),
            Err(DispatchError::Policy(InputBindingError::Stale))
        );
        assert!(bind_b.is_active());
        assert_eq!(second.queued_len(), 1);
        assert!(bind_a.release(&mut second).is_none());
        assert!(bind_b.is_active());
        assert_eq!(second.queued_len(), 1);

        // Out-of-order dispatch leaves both events queued.
        let id_b2 = second.queue_key(0x04, false).unwrap();
        assert_eq!(
            bind_b.dispatch(&mut second, id_b2, |ev, _| Ok::<_, ()>(ev)),
            Err(DispatchError::Policy(InputBindingError::Conflict))
        );
        assert_eq!(second.queued_len(), 2);

        // Rejected head event is consumed without recording held state.
        let view = ViewSize {
            width: 1920,
            height: 1080,
        };
        assert!(
            bind_b
                .dispatch(&mut second, id_b, |ev, _| Ok::<_, ()>(ev))
                .is_ok()
        );
        assert!(
            bind_b
                .dispatch(&mut second, id_b2, |ev, _| Ok::<_, ()>(ev))
                .is_ok()
        );
        let bad_ptr = second
            .queue_pointer(app_b.key, view, 100.0, 100.0, PointerAction::Down(6))
            .unwrap();
        // Inject an out-of-bounds physical point directly to verify rejection leaves held clean.
        if let Some(QueuedEvent::Pointer { point, .. }) = second.queued.get_mut(&bad_ptr) {
            *point = SurfacePoint {
                physical_x: -1,
                physical_y: 20_000,
                logical_x: -1,
                logical_y: 20_000,
            };
        }
        assert_eq!(
            bind_b.dispatch(&mut second, bad_ptr, |ev, _| match ev {
                QueuedEvent::Pointer { point, .. }
                    if point.physical_x < 0 || point.physical_y >= 16_384 =>
                {
                    Err("bad-point")
                }
                _ => Ok(ev),
            }),
            Err(DispatchError::Event("bad-point"))
        );
        assert!(second.held_inputs().is_empty());
        assert_eq!(second.queued_len(), 0);
        assert!(bind_b.is_active());
    }
}
