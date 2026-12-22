//! Private Work video for authenticated application windows. Receiving a
//! complete frame never grants input. Only the renderer can confirm that a
//! frame for this exact subscription and window reached the display.

use crate::video::{Frame, FrameType, VideoConfig, VideoEvent, VideoReceiver, VideoSignal};
use nightjar_policy::workstation::{
    FrameStamp, Role, catalog,
    panel::Scene,
    windows::{
        Incarnation, Rect, ReleaseReport, Surface, SurfaceFrame, SurfaceKey, SurfaceKind,
        SurfaceSnapshot, VideoBinding, VideoReservation, WindowController, WindowId,
    },
};
use rand_core::{OsRng, RngCore};
use rubylight_native_api::workspace::{Application, Topology};
pub use rubylight_wire::work_video::{Error, Invitation, Request, Track};
use rubylight_wire::work_video::{PACKET_SIZE, Stream};
use std::collections::BTreeMap;
use std::sync::{Mutex, Weak};

pub struct Pending {
    request: Request,
    reservation: VideoReservation,
}

impl Pending {
    pub fn new(
        controller: &mut WindowController,
        stamp: FrameStamp,
        revision: u64,
    ) -> Result<Self, Error> {
        let mut challenge = [0; 16];
        OsRng
            .try_fill_bytes(&mut challenge)
            .map_err(|_| Error::Unavailable)?;
        let request = Request {
            challenge,
            selection: stamp.selection_revision,
            presentation: stamp.presentation.raw(),
            revision,
            viewer: controller.session().scope().ok_or(Error::Stale)?.role == Role::Viewer,
        };
        request.validate()?;
        let reservation = controller
            .reserve_video(stamp, revision)
            .map_err(|_| Error::Stale)?;
        Ok(Self {
            request,
            reservation,
        })
    }

    pub fn request(&self) -> Request {
        self.request
    }

    fn check_tls(
        &self,
        controller: &WindowController,
        tls: &rubylight_wire::work_bind::Client,
        workspace: bool,
    ) -> Result<(), Error> {
        let stamp = self.reservation.stamp();
        if stamp.generation != tls.generation() {
            return Err(Error::Stale);
        }
        if workspace {
            if self.request.viewer
                || !controller
                    .session()
                    .scope()
                    .is_some_and(|scope| scope.owns_input())
            {
                return Err(Error::Denied);
            }
            controller
                .session()
                .check_workspace_attachment(stamp, tls.attachment())
                .map_err(|_| Error::Denied)?;
        }
        self.reservation
            .check(controller)
            .map_err(|_| Error::Stale)?;
        controller
            .session()
            .pin_video_transport(stamp, tls.connection_id(), |owner| {
                tls.pin_owner(owner).is_ok()
            })
            .map_err(|_| Error::Stale)?;
        Ok(())
    }

    /// Bind a pending local video reservation to the exact authenticated Work
    /// generation and produce the request bytes for the caller to send over
    /// TLS. Workspace requests are controller-only and require the current
    /// catalog attachment.
    pub fn negotiate(
        self,
        controller: &WindowController,
        tls: &mut rubylight_wire::work_bind::Client,
        workspace: bool,
    ) -> Result<(Negotiation, [u8; rubylight_wire::work_bind::REQUEST_LEN]), Error> {
        self.check_tls(controller, tls, workspace)?;
        let (wire, bytes) = tls.begin(rubylight_wire::work_bind::Request::Video {
            request: self.request,
            workspace,
        })?;
        Ok((
            Negotiation {
                pending: self,
                wire,
                workspace,
            },
            bytes,
        ))
    }

    pub fn accept(
        self,
        controller: &mut WindowController,
        attachment: &str,
        invite: Invitation,
    ) -> Result<(Video, ReleaseReport), Error> {
        let stamp = self.reservation.stamp();
        let streams = invite.accept(attachment, stamp.generation, self.request)?;
        self.install(
            controller,
            None,
            streams.into_iter().map(|stream| (stream, None)),
        )
    }

    /// Only the current paired workspace controller can accept saved
    /// application identities. Never infer them from window IDs or order.
    pub fn accept_workspace(
        self,
        controller: &mut WindowController,
        attachment: &str,
        invite: Invitation,
    ) -> Result<(Video, ReleaseReport), Error> {
        let stamp = self.reservation.stamp();
        controller
            .session()
            .check_workspace_attachment(stamp, attachment)
            .map_err(|_| Error::Denied)?;
        let (streams, topology) =
            invite.accept_with_topology(attachment, stamp.generation, self.request)?;
        self.install(
            controller,
            Some(topology),
            streams.into_iter().map(|(stream, app)| {
                (
                    stream,
                    Some(Application {
                        id: app.id,
                        reopen: app.reopen,
                    }),
                )
            }),
        )
    }

    fn install(
        self,
        controller: &mut WindowController,
        topology: Option<Topology>,
        streams: impl ExactSizeIterator<Item = (Stream, Option<Application>)>,
    ) -> Result<(Video, ReleaseReport), Error> {
        let stamp = self.reservation.stamp();
        let mut slots = BTreeMap::new();
        let mut surfaces = Vec::with_capacity(streams.len());
        for (Stream { track, key }, application) in streams {
            if let Some(displays) = &topology {
                displays
                    .placement_display(track.x, track.y, track.width, track.height, track.scale_pct)
                    .ok_or(Error::Invalid)?;
            }
            let surface = SurfaceKey::new(
                WindowId::new(track.window),
                Incarnation::new(track.incarnation),
            );
            let mut receiver = VideoReceiver::new(VideoConfig {
                format: track.format,
                packet_size: PACKET_SIZE,
                app_version: [7, 1, 431, -1],
                rfi: false,
                pyrowave_records: false,
                colorspace: track.colorspace,
                encryption_key: Some(*key),
                early_chunks: false,
                capture_timing: false,
            });
            receiver.set_hdr_active(track.hdr);
            slots.insert(
                surface,
                Slot {
                    track,
                    application,
                    receiver,
                    pending: None,
                    last: None,
                    in_flight: None,
                },
            );
            surfaces.push(Surface {
                key: surface,
                kind: SurfaceKind::Application,
                parent: None,
                modal: false,
                bounds: Rect {
                    x: track.x,
                    y: track.y,
                    width: track.width,
                    height: track.height,
                },
                scale_pct: track.scale_pct,
            });
        }
        // Keep a still-present focused surface, and only default to the
        // single track when there is no ambiguity. With several tracks the
        // platform's real focus gesture selects one instead of guessing the
        // first window in host order.
        let focused = controller
            .focused()
            .filter(|key| surfaces.iter().any(|s| s.key == *key))
            .or_else(|| (surfaces.len() == 1).then(|| surfaces[0].key));
        let snapshot = SurfaceSnapshot {
            stamp,
            revision: self.request.revision,
            focused,
            surfaces,
        };
        let (binding, slots, release) = self
            .reservation
            .install(
                controller,
                snapshot,
                Slots {
                    data: Mutex::new(slots),
                    topology,
                },
            )
            .map_err(|_| Error::Stale)?;
        Ok((
            Video {
                binding,
                slots,
                events: Vec::new(),
            },
            release,
        ))
    }
}

/// One outstanding TLS video negotiation retaining the local reservation and
/// the authenticated wire request until the matching reply is consumed.
pub struct Negotiation {
    pending: Pending,
    wire: rubylight_wire::work_bind::Pending,
    workspace: bool,
}

impl Negotiation {
    /// Recheck generation, workspace authorization, the exact current
    /// reservation, and transport ownership before consuming the matching TLS
    /// reply and installing the authenticated video subscription.
    pub fn accept(
        self,
        controller: &mut WindowController,
        tls: &mut rubylight_wire::work_bind::Client,
        response: &[u8],
    ) -> Result<(Video, ReleaseReport), Error> {
        self.pending.check_tls(controller, tls, self.workspace)?;
        let Self {
            pending,
            wire,
            workspace,
        } = self;
        let invitation = tls.finish(wire, response)?;
        let rubylight_wire::work_bind::Invitation::Video(invite) = invitation else {
            return Err(Error::Invalid);
        };
        if workspace {
            pending.accept_workspace(controller, tls.attachment(), invite)
        } else {
            pending.accept(controller, tls.attachment(), invite)
        }
    }
}

struct Slot {
    track: Track,
    application: Option<Application>,
    receiver: VideoReceiver,
    // At most one decode submission per surface. Tickets held by an old
    // renderer never keep the payload or the decryptor alive.
    pending: Option<Frame>,
    last: Option<u32>,
    in_flight: Option<u32>,
}
// Topology and application identities expire with their decryptors.
struct Slots {
    data: Mutex<BTreeMap<SurfaceKey, Slot>>,
    topology: Option<Topology>,
}

pub struct Video {
    binding: VideoBinding,
    slots: Weak<Slots>,
    events: Vec<VideoEvent>,
}

pub struct Picture {
    slots: Weak<Slots>,
    frame: SurfaceFrame,
}

impl Picture {
    pub fn surface(&self) -> SurfaceKey {
        self.frame.surface
    }
    pub fn revision(&self) -> u64 {
        self.frame.revision
    }
}

#[derive(Default)]
pub struct Received {
    pub picture: Option<Picture>,
    pub request_keyframe: bool,
}

impl Video {
    /// Build a placement snapshot only after every approved application
    /// reached the renderer. The slot table is retired with the video lease.
    pub fn workspace_scene(
        &self,
        controller: &WindowController,
    ) -> Result<(u64, Scene), catalog::Error> {
        let stamp = self
            .binding
            .check(controller)
            .map_err(|_| catalog::Error::Stale)?;
        controller.session().check_workspace_scope(stamp)?;
        let revision = self.binding.revision();
        let resources = self.slots.upgrade().ok_or(catalog::Error::Stale)?;
        let displays = resources
            .topology
            .as_ref()
            .ok_or(catalog::Error::Unavailable)?
            .displays();
        let slots = resources
            .data
            .lock()
            .map_err(|_| catalog::Error::Unavailable)?;
        let mut applications = Vec::with_capacity(slots.len());
        for (&key, slot) in slots.iter() {
            let app = slot.application.ok_or(catalog::Error::Unavailable)?;
            slot.last.ok_or(catalog::Error::Stale)?;
            applications.push((key, app));
        }
        let scene = controller.workspace_scene(stamp, revision, displays, &applications)?;
        Ok((revision, scene))
    }

    /// Returns `(track_count, any_unpresented)` for the live video slot table so callers can
    /// skip rebuilding `workspace_scene` once every track has presented a frame.
    pub fn track_presentation_state(&self) -> Option<(usize, bool)> {
        let resources = self.slots.upgrade()?;
        let slots = resources.data.lock().ok()?;
        let any_unpresented = slots.values().any(|slot| slot.last.is_none());
        Some((slots.len(), any_unpresented))
    }

    /// A routing hint selects exactly one decryptor. Never try another key
    /// after a failure or deliver data based on the clear video header.
    /// Reuses an internal `Vec<VideoEvent>` across calls.
    pub fn receive(
        &mut self,
        controller: &WindowController,
        key: SurfaceKey,
        packet: &[u8],
        now_us: u64,
    ) -> Result<Received, Error> {
        let mut events = std::mem::take(&mut self.events);
        let result = self.receive_into(controller, key, packet, now_us, &mut events);
        events.clear();
        self.events = events;
        result
    }

    /// Like [`Self::receive`], reusing the caller-provided `events` scratch vector.
    pub fn receive_into(
        &mut self,
        controller: &WindowController,
        key: SurfaceKey,
        packet: &[u8],
        now_us: u64,
        events: &mut Vec<VideoEvent>,
    ) -> Result<Received, Error> {
        let stamp = self.binding.check(controller).map_err(|_| Error::Stale)?;
        let resources = self.slots.upgrade().ok_or(Error::Stale)?;
        let mut slots = resources.data.lock().map_err(|_| Error::Unavailable)?;
        let slot = slots.get_mut(&key).ok_or(Error::Stale)?;
        if packet.len() < 64 || packet.len() > slot.receiver.max_datagram_size() {
            return Err(Error::Invalid);
        }
        let before = slot.receiver.stats().decrypt_failures;
        events.clear();
        slot.receiver.receive_in_batch(packet, now_us, false, events);
        if slot.receiver.stats().decrypt_failures != before {
            events.clear();
            return Err(Error::Invalid);
        }
        let mut received = Received::default();
        for event in events.drain(..) {
            match event {
                VideoEvent::Frame(frame) => {
                    if !(1..=0x7fff_ffff).contains(&frame.number) {
                        return Err(Error::Invalid);
                    }
                    let tag = SurfaceFrame {
                        stamp,
                        snapshot_revision: self.binding.revision(),
                        surface: key,
                        revision: slot.track.base + u64::from(frame.number),
                    };
                    self.binding
                        .check_frame(controller, tag)
                        .map_err(|_| Error::Stale)?;
                    let expected_prev = slot.in_flight.or(slot.last);
                    if frame.frame_type != FrameType::Idr
                        && expected_prev.and_then(|n| n.checked_add(1)) != Some(frame.number)
                    {
                        // This also covers a renderer which skipped an outstanding
                        // submission. Never hand a decoder an orphaned delta.
                        slot.last = None;
                        slot.in_flight = None;
                        slot.pending = None;
                        received.picture = None;
                        received.request_keyframe = true;
                        continue;
                    }
                    slot.pending = Some(frame);
                    received.picture = Some(Picture {
                        slots: self.slots.clone(),
                        frame: tag,
                    });
                }
                VideoEvent::Signal(
                    VideoSignal::RequestIdr | VideoSignal::InvalidateFrames { .. },
                ) => {
                    received.request_keyframe = true;
                }
                _ => {}
            }
        }
        Ok(received)
    }

    /// Validates `picture` and takes its pending encoded [`Frame`] for off-thread decode
    /// without recording a presentation receipt yet. Call [`Self::complete_present`] only
    /// after native presentation succeeds, or [`Self::abort_present`] on failure.
    pub fn begin_present(
        &mut self,
        controller: &WindowController,
        picture: Picture,
        require_idr: bool,
    ) -> Result<(Track, Frame, Picture), Error> {
        if !self.slots.ptr_eq(&picture.slots) {
            return Err(Error::Stale);
        }
        let tag = picture.frame;
        self.binding
            .check_frame(controller, tag)
            .map_err(|_| Error::Stale)?;
        let resources = self.slots.upgrade().ok_or(Error::Stale)?;
        let mut slots = resources.data.lock().map_err(|_| Error::Unavailable)?;
        let slot = slots.get_mut(&tag.surface).ok_or(Error::Stale)?;
        let Some(pending) = slot.pending.as_ref() else {
            return Err(Error::Stale);
        };
        if slot.track.base + u64::from(pending.number) != tag.revision {
            return Err(Error::Stale);
        }
        if require_idr && pending.frame_type != FrameType::Idr {
            return Err(Error::Unavailable);
        }
        let frame = slot.pending.take().ok_or(Error::Stale)?;
        slot.in_flight = Some(frame.number);
        Ok((slot.track, frame, picture))
    }

    /// Records the presentation receipt for a previously taken async decode `picture`
    /// strictly after decoded pixels reached the native window.
    pub fn complete_present(
        &mut self,
        controller: &mut WindowController,
        picture: Picture,
        frame_number: u32,
        frame_type: FrameType,
    ) -> Result<(), Error> {
        if !self.slots.ptr_eq(&picture.slots) {
            return Err(Error::Stale);
        }
        let tag = picture.frame;
        if self.binding.check_frame(controller, tag).is_err()
            || self.binding.present(controller, tag).is_err()
        {
            self.clear_failed_slot(&picture, frame_number);
            return Err(Error::Stale);
        }
        let Some(resources) = self.slots.upgrade() else {
            return Err(Error::Stale);
        };
        let Ok(mut slots) = resources.data.lock() else {
            return Err(Error::Unavailable);
        };
        let Some(slot) = slots.get_mut(&tag.surface) else {
            return Err(Error::Stale);
        };
        slot.last = Some(frame_number);
        if slot.in_flight == Some(frame_number) {
            slot.in_flight = None;
        }
        slot.receiver.frame_decoded(frame_type);
        Ok(())
    }

    fn clear_failed_slot(&self, picture: &Picture, frame_number: u32) {
        let Some(resources) = self.slots.upgrade() else {
            return;
        };
        let Ok(mut slots) = resources.data.lock() else {
            return;
        };
        if let Some(slot) = slots.get_mut(&picture.frame.surface) {
            if slot.in_flight == Some(frame_number) {
                slot.in_flight = None;
            }
            if slot.last.is_none_or(|n| n <= frame_number) {
                slot.last = None;
            }
        }
    }

    /// Clears in-flight/last state after an async decode or presentation failure so the
    /// next non-IDR delta frame is rejected until a fresh IDR arrives.
    pub fn abort_present(&mut self, picture: Picture, frame_number: u32) {
        if !self.slots.ptr_eq(&picture.slots) {
            return;
        }
        self.clear_failed_slot(&picture, frame_number);
    }

    /// The callback decodes and displays this frame on its specified surface.
    /// On failure the caller should request an independent picture. No earlier
    /// ticket can be substituted and no receiver lock is held during rendering.
    pub fn present(
        &mut self,
        controller: &mut WindowController,
        picture: Picture,
        render: impl FnOnce(Track, &Frame) -> bool,
    ) -> Result<(), Error> {
        if !self.slots.ptr_eq(&picture.slots) {
            return Err(Error::Stale);
        }
        let tag = picture.frame;
        self.binding
            .check_frame(controller, tag)
            .map_err(|_| Error::Stale)?;
        let resources = self.slots.upgrade().ok_or(Error::Stale)?;
        let (track, frame) = {
            let mut slots = resources.data.lock().map_err(|_| Error::Unavailable)?;
            let slot = slots.get_mut(&tag.surface).ok_or(Error::Stale)?;
            if !slot
                .pending
                .as_ref()
                .is_some_and(|frame| slot.track.base + u64::from(frame.number) == tag.revision)
            {
                return Err(Error::Stale);
            }
            slot.last = None;
            slot.in_flight = None;
            (slot.track, slot.pending.take().ok_or(Error::Stale)?)
        };
        if !render(track, &frame) {
            return Err(Error::Unavailable);
        }
        self.binding
            .present(controller, tag)
            .map_err(|_| Error::Stale)?;
        let mut slots = resources.data.lock().map_err(|_| Error::Unavailable)?;
        let slot = slots.get_mut(&tag.surface).ok_or(Error::Stale)?;
        slot.last = Some(frame.number);
        slot.receiver.frame_decoded(frame.frame_type);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_policy::workstation::{
        AttachmentResponse, AttachmentResult, FrameStamp, PresentationId, Role, Scope, WorkOffer,
        windows::{Incarnation, WindowId},
    };

    fn attached() -> (WindowController, FrameStamp) {
        let mut controller = WindowController::new();
        controller.negotiate(WorkOffer::Compatible);
        let scope = Scope {
            presentation: PresentationId::new(7),
            role: Role::Control,
        };
        let begin = controller.begin_attach(scope).unwrap();
        let accepted = controller
            .receive_attachment(AttachmentResponse {
                request: begin.request.request,
                selection_revision: begin.request.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation: 11,
                    isolation_verified: true,
                    scope,
                },
            })
            .unwrap();
        let stamp = FrameStamp {
            generation: accepted.generation,
            selection_revision: accepted.selection_revision,
            presentation: accepted.scope.presentation,
        };
        (controller, stamp)
    }

    fn track(window: u64) -> Track {
        Track {
            window,
            incarnation: 1,
            base: 1,
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            scale_pct: 100,
            video_width: 1280,
            video_height: 720,
            format: 0x0100,
            colorspace: 1,
            hdr: false,
            packing: 0,
            full_range: false,
        }
    }

    fn accept_tracks(
        controller: &mut WindowController,
        stamp: FrameStamp,
        revision: u64,
        tracks: &[Track],
    ) -> Video {
        let pending = Pending::new(controller, stamp, revision).unwrap();
        let request = pending.request();
        let mut secret = [0x5A; 32];
        let (_streams, invitation) = rubylight_wire::work_video::Invitation::issue(
            &mut secret,
            [0x33; 16],
            "work_tok",
            stamp.generation,
            request,
            tracks,
        )
        .unwrap();
        pending
            .accept(controller, "work_tok", invitation)
            .map(|(video, _)| video)
            .unwrap()
    }

    #[test]
    fn video_focus_defaults_only_when_unambiguous_for_multi_track_layouts() {
        let (mut controller, stamp) = attached();
        let single = [track(10)];
        let _single_video = accept_tracks(&mut controller, stamp, 1, &single);
        let only = SurfaceKey::new(WindowId::new(10), Incarnation::new(1));
        assert_eq!(controller.focused(), Some(only));
        assert_eq!(controller.snapshot().unwrap().focused, Some(only));

        let (mut controller, stamp) = attached();
        let tracks = [track(10), track(20)];
        let _multi_video = accept_tracks(&mut controller, stamp, 1, &tracks);
        assert_eq!(
            controller.focused(),
            None,
            "2+ tracks without an explicit focus hint must not guess the first track"
        );
        assert_eq!(controller.snapshot().unwrap().focused, None);
        let second = SurfaceKey::new(WindowId::new(20), Incarnation::new(1));
        controller.focus_surface(second).unwrap();
        assert_eq!(controller.focused(), Some(second));
    }
}
