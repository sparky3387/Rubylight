//! Integration checks for the portable multi-window controller over the encrypted
//! video loopback. Keys, incarnations and isolation evidence are test fixtures.

use super::{Loopback, SCOPE, host, video_receiver};
use butterpollo_media_policy::packet::VideoPacketizer;
use host::{ActionKind, PresentationFrame, Refusal as HostRefusal};
use nightjar_core::video::{FrameType, VideoEvent, VideoReceiver};
use nightjar_policy::workstation::{
    AttachmentResponse, AttachmentResult, FrameStamp, InputId, LossReason, Refusal, WorkOffer,
    windows::{
        Error, HeldInput, Incarnation, PointerAction, Rect, ReleaseReport, Surface, SurfaceFrame,
        SurfaceKey, SurfaceKind, SurfaceSnapshot, ViewSize, WindowAction, WindowController,
        WindowId,
    },
};

fn surface(
    window: u64,
    incarnation: u64,
    kind: SurfaceKind,
    parent: Option<SurfaceKey>,
) -> Surface {
    Surface {
        key: SurfaceKey::new(WindowId::new(window), Incarnation::new(incarnation)),
        kind,
        parent,
        modal: kind == SurfaceKind::Dialog,
        bounds: Rect {
            x: 100,
            y: 80,
            width: 1280,
            height: 720,
        },
        scale_pct: 100,
    }
}

// Test-only mapping: one distinct transport key names one window incarnation.
fn stream_key(surface: SurfaceKey) -> [u8; 16] {
    match (surface.window.raw(), surface.incarnation.raw()) {
        (1, 1) => [1; 16],
        (2, 1) => [2; 16],
        (3, 1) => [3; 16],
        (2, 2) => [4; 16],
        _ => panic!("no test stream for {surface:?}"),
    }
}

pub(super) fn picture(marker: u8) -> Vec<u8> {
    let mut frame = vec![
        0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, 0, 0, 0, 1, 0x65,
    ];
    frame.resize(2000, 0xab);
    frame[512..520].fill(marker);
    frame
}

fn encode(sender: &mut VideoPacketizer, bytes: &[u8], idr: bool, ts: u32) -> Vec<Vec<u8>> {
    sender.encode(bytes, idr, ts, 1000).unwrap()
}

fn has_frame(events: &[VideoEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, VideoEvent::Frame(_)))
}

struct Stream {
    sender: VideoPacketizer,
    receiver: VideoReceiver,
}

impl Stream {
    fn new(work: &Loopback, key: [u8; 16]) -> Self {
        let mut sender = work.sender.clone();
        (sender.sequence, sender.iv_counter, sender.frame, sender.key) = (0, 0, 1, Some(key));
        let receiver = video_receiver(key);
        Self { sender, receiver }
    }

    fn recv(&mut self, work: &Loopback, packets: &[Vec<u8>], ts: u64) -> Vec<VideoEvent> {
        let mut events = Vec::new();
        let mut datagram = [0; 2048];
        let receiver = &mut self.receiver;
        for packet in packets {
            let size = work.datagram(packet, &mut datagram);
            receiver.receive(&datagram[..size], ts, &mut events);
        }
        events
    }

    fn deliver(&mut self, work: &mut Loopback, bytes: &[u8], idr: bool) -> Vec<u8> {
        host_check(work).unwrap();
        let number = self.sender.frame;
        let packets = encode(&mut self.sender, bytes, idr, number * 1500);
        let events = self.recv(work, &packets, u64::from(number) * 16_666);
        let frame = events
            .iter()
            .find_map(|event| match event {
                VideoEvent::Frame(frame) => Some(frame),
                _ => None,
            })
            .expect("Nightjar did not reassemble the frame");
        assert_eq!(frame.number, number);
        assert_eq!(frame.frame_type == FrameType::Idr, idr);
        let data = frame.data().to_owned();
        work.client.accept_frame(work.stamp).unwrap();
        data
    }
}

fn host_check(work: &Loopback) -> Result<(), HostRefusal> {
    let frame = PresentationFrame {
        presentation: work.attachment.presentation,
        secure_prompt: false,
    };
    work.host
        .validate_presentation_frame(&work.attachment, &frame)
}

fn frame(s: FrameStamp, n: u64, surface: SurfaceKey, r: u64) -> SurfaceFrame {
    SurfaceFrame {
        stamp: s,
        snapshot_revision: n,
        surface,
        revision: r,
    }
}

fn snap(
    s: FrameStamp,
    revision: u64,
    surfaces: Vec<Surface>,
    focused: SurfaceKey,
) -> SurfaceSnapshot {
    SurfaceSnapshot {
        stamp: s,
        revision,
        surfaces,
        focused: Some(focused),
    }
}

fn show(c: &mut WindowController, s: FrameStamp, n: u64, surface: SurfaceKey, r: u64) {
    c.accept_surface_frame(frame(s, n, surface, r)).unwrap();
}

/// Attach a focused app window to the actual portable Nightjar controller.
#[cfg(any(target_os = "linux", windows))]
pub(super) fn presented_app(
    generation: u64,
    sequence: u64,
    window_key: (u64, u64),
) -> (WindowController, SurfaceKey, FrameStamp) {
    let (mut controller, key, stamp) = attached_app(generation, window_key);
    show(&mut controller, stamp, 1, key, sequence);
    (controller, key, stamp)
}

#[cfg(any(target_os = "linux", windows))]
pub(super) fn attached_app(
    generation: u64,
    window_key: (u64, u64),
) -> (WindowController, SurfaceKey, FrameStamp) {
    let mut controller = WindowController::new();
    controller.negotiate(WorkOffer::Compatible);
    let request = controller.begin_attach(SCOPE).unwrap().request;
    controller
        .receive_attachment(AttachmentResponse {
            request: request.request,
            selection_revision: request.selection_revision,
            result: AttachmentResult::Affirmative {
                generation,
                isolation_verified: true,
                scope: request.scope,
            },
        })
        .unwrap();
    let stamp = FrameStamp {
        generation,
        selection_revision: request.selection_revision,
        presentation: SCOPE.presentation,
    };
    let mut app = surface(window_key.0, window_key.1, SurfaceKind::Application, None);
    app.scale_pct = 200;
    let key = app.key;
    apply(&mut controller, snap(stamp, 1, vec![app], key));
    assert_eq!(controller.queue_key(65, true), Err(Error::NotPresented));
    (controller, key, stamp)
}

/// Feed actual client-local coordinates into the worker's read-only hit test
/// after the process fixture reassembles its first encrypted picture.
#[cfg(any(target_os = "linux", windows))]
pub(super) fn presented_targets(
    generation: u64,
    sequence: u64,
) -> [host::presentation::feed::InputTarget; 2] {
    use host::presentation::feed::InputTarget;
    use nightjar_policy::workstation::windows::QueuedEvent;
    let (mut controller, key, _) = presented_app(generation, sequence, (2, 1));
    let view = ViewSize {
        width: 640,
        height: 480,
    };
    assert!(
        controller
            .queue_pointer(key, view, 320.0, 20.0, PointerAction::Move)
            .is_err()
    );
    let pointer = controller
        .queue_pointer(key, view, 320.0, 240.0, PointerAction::Move)
        .unwrap();
    let QueuedEvent::Pointer { surface, point, .. } = controller.dispatch(pointer).unwrap() else {
        panic!()
    };
    assert_eq!(surface, key);
    assert_eq!((point.logical_x, point.logical_y), (320, 180));
    let keyboard = controller.queue_key(65, true).unwrap();
    assert!(
        matches!(controller.dispatch(keyboard),Ok(QueuedEvent::Key{surface,..}) if surface==key)
    );
    assert_eq!(controller.emergency_release().released.len(), 1);
    [
        InputTarget::Keyboard {},
        InputTarget::Pointer {
            x: point.physical_x.try_into().unwrap(),
            y: point.physical_y.try_into().unwrap(),
        },
    ]
}

fn apply(c: &mut WindowController, s: SurfaceSnapshot) -> ReleaseReport {
    c.apply_snapshot(s).unwrap()
}

fn action(c: &mut WindowController, surface: SurfaceKey, a: WindowAction) -> InputId {
    c.queue_action(surface, a).unwrap()
}

fn fixture() -> (Loopback, WindowController, FrameStamp, Surface, Surface) {
    let work = Loopback::new();
    let mut controller = WindowController::new();
    controller.negotiate(WorkOffer::Compatible);
    let request = controller.begin_attach(SCOPE).unwrap().request;
    controller
        .receive_attachment(AttachmentResponse {
            request: request.request,
            selection_revision: request.selection_revision,
            result: AttachmentResult::Affirmative {
                generation: work.attachment.generation,
                isolation_verified: work.host.isolation().is_some(),
                scope: request.scope,
            },
        })
        .unwrap();
    let stamp = work.stamp;
    let monitor = surface(1, 1, SurfaceKind::Monitor, None);
    let app = surface(2, 1, SurfaceKind::Application, None);
    (work, controller, stamp, monitor, app)
}

#[test]
fn surface_streams_are_incarnation_keyed_and_reject_swapped_or_delayed_media() {
    let (mut work, mut controller, stamp, monitor, mut app) = fixture();
    let (monitor_key, app_key) = (monitor.key, app.key);
    assert_eq!(stream_key(monitor_key), [1; 16]);
    assert_eq!(stream_key(app_key), [2; 16]);
    apply(&mut controller, snap(stamp, 1, vec![monitor, app], app_key));
    let left_frame = work.deliver(&picture(0x41), true);
    assert!(left_frame.windows(8).any(|bytes| bytes == [0x41; 8]));
    let mut right = Stream::new(&work, stream_key(app_key));
    let right_frame = right.deliver(&mut work, &picture(0x42), true);
    assert!(right_frame.windows(8).any(|bytes| bytes == [0x42; 8]));
    show(&mut controller, stamp, 1, monitor_key, 1);
    show(&mut controller, stamp, 1, app_key, 1);
    let swapped = encode(&mut work.sender, &picture(0x43), true, 12_345);
    let events = right.recv(&work, &swapped[..1], 90_000);
    assert_eq!(right.receiver.stats().decrypt_failures, 1);
    assert!(!has_frame(&events));

    let view = ViewSize {
        width: 1280,
        height: 720,
    };
    let down = controller.queue_pointer(app_key, view, 200.0, 200.0, PointerAction::Down(1));
    controller.dispatch(down.unwrap()).unwrap();
    let pending = action(&mut controller, app_key, WindowAction::Minimize);
    let held = HeldInput::PointerButton {
        surface: app_key,
        button: 1,
    };
    assert_eq!(controller.held_inputs(), vec![held]);
    let delayed = encode(&mut right.sender, &picture(0x55), false, 20_000);
    app.bounds.width = 1024;
    app.bounds.height = 576;
    let release = apply(&mut controller, snap(stamp, 2, vec![monitor, app], app_key));
    assert_eq!(release.dropped_events, 1);
    assert_eq!(release.released, vec![held]);
    assert_eq!(
        controller.dispatch(pending),
        Err(Error::Refused(Refusal::StaleInput))
    );

    assert!(has_frame(&right.recv(&work, &delayed, 20_000)));
    host_check(&work).unwrap();
    for revision in [1, 2] {
        assert_eq!(
            controller.accept_surface_frame(frame(stamp, 1, app_key, revision)),
            Err(Error::Refused(Refusal::StaleFrame))
        );
    }
    assert_eq!(controller.queue_key(65, true), Err(Error::NotPresented));
    right.deliver(&mut work, &picture(0x56), true);
    show(&mut controller, stamp, 2, app_key, 2);
    assert!(controller.queue_key(65, true).is_ok());
    let reused = surface(2, 2, SurfaceKind::Application, None);
    assert_ne!(stream_key(reused.key), stream_key(app_key));
}

#[test]
fn modal_focus_and_attachment_loss_tear_down_held_input_queued_actions_and_media() {
    let (mut work, mut controller, stamp, monitor, app) = fixture();
    let app_key = app.key;
    let dialog = surface(3, 1, SurfaceKind::Dialog, Some(app_key));
    let dialog_key = dialog.key;
    assert_eq!(stream_key(dialog_key), [3; 16]);
    apply(&mut controller, snap(stamp, 1, vec![monitor, app], app_key));
    let mut app_stream = Stream::new(&work, stream_key(app_key));
    app_stream.deliver(&mut work, &picture(0x42), true);
    show(&mut controller, stamp, 1, app_key, 1);
    let held = controller.queue_key(65, true).unwrap();
    controller.dispatch(held).unwrap();
    let pending = action(&mut controller, app_key, WindowAction::Minimize);

    let next = snap(stamp, 2, vec![monitor, app, dialog], app_key);
    let release = apply(&mut controller, next);
    assert_eq!(controller.focused(), Some(dialog_key));
    assert_eq!(release.dropped_events, 1);
    assert_eq!(
        release.released,
        vec![HeldInput::Key {
            surface: app_key,
            code: 65
        }]
    );
    assert_eq!(
        controller.dispatch(pending),
        Err(Error::Refused(Refusal::StaleInput))
    );
    let blocked = controller.queue_action(app_key, WindowAction::Close);
    assert_eq!(blocked, Err(Error::ModalBlocked));

    let mut dialog_stream = Stream::new(&work, stream_key(dialog_key));
    dialog_stream.deliver(&mut work, &picture(0x43), true);
    show(&mut controller, stamp, 2, dialog_key, 1);
    let held = controller.queue_key(67, true).unwrap();
    controller.dispatch(held).unwrap();
    let pending = controller.queue_key(68, true).unwrap();
    let delayed = encode(&mut dialog_stream.sender, &picture(0x44), false, 30_000);

    let action = work
        .host
        .queue(&work.attachment, ActionKind::Input)
        .unwrap();
    let dropped = work.host.revoke("device");
    assert!(dropped.stop_media && dropped.clear_frames && dropped.release_input);
    assert!(work.host.dispatch(action, None).is_err());
    let lost = controller.lose(LossReason::Revoked);
    assert!(lost.stop_media && lost.clear_frames && lost.release_input && lost.keep_work_running);
    assert!(controller.snapshot().is_none());
    assert!(controller.held_inputs().is_empty());
    assert_eq!(controller.queued_len(), 0);
    assert_eq!(
        controller.dispatch(pending),
        Err(Error::Refused(Refusal::StaleInput))
    );

    assert!(has_frame(&dialog_stream.recv(&work, &delayed, 30_000)));
    assert_eq!(host_check(&work), Err(HostRefusal::NotActive));
    assert_eq!(
        controller.accept_surface_frame(frame(stamp, 2, dialog_key, 2)),
        Err(Error::Refused(Refusal::NotAttached))
    );
    assert_eq!(
        controller.queue_key(69, true),
        Err(Error::Refused(Refusal::Blocked))
    );
}
