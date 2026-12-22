//! Two-process window input tests. The limited worker updates an in-memory
//! indicator. Read it back from its next picture, independently of the input
//! response. No OS audio, keyboard, mouse, capture or display is used.

use super::super::super::windows::presented_app;
use super::super::TestHost;
use super::super::binding::Paired;
use super::RunDue;
use super::{
    ApprovalScope, Arc, AttachRequest, Calls, DeviceSession, Mutex, ProviderError, connected, host,
};
use host::presentation::{
    Receiver,
    bridge::AccessUnit,
    feed::{
        Feed, WindowSource,
        input::{Endpoint, Event, Link, Outcome},
    },
};
use nightjar_core::work_input::{Error, Input, Pending};
use nightjar_policy::workstation::windows::{
    PointerAction, SurfaceKey, ViewSize, WindowController,
};

const MARKER: u8 = 127;
const SHIFT_BEFORE_RELEASE: u8 = 113;
const SHIFT_DURING_DELIVERY: u8 = 112;
pub(super) const IDLE_SHIFT: u8 = 111;
pub(super) const IDLE_RECHECK_ERROR: u8 = 110;
pub(super) const IDLE_ENDPOINT_LOSS: u8 = 109;

// Successful key downs, pointer operations, held keys, held buttons, releases.
#[derive(Default)]
pub(super) struct Synthetic {
    counters: Mutex<[u32; 5]>,
    // The app root stays valid while another eligible control takes focus.
    second_control: std::sync::atomic::AtomicBool,
}

impl Synthetic {
    pub(super) fn endpoint(self: &Arc<Self>, marker: u8) -> Option<Box<dyn Endpoint>> {
        matches!(
            marker,
            MARKER
                | 126
                | 118
                | SHIFT_BEFORE_RELEASE
                | SHIFT_DURING_DELIVERY
                | IDLE_SHIFT
                | IDLE_RECHECK_ERROR
                | IDLE_ENDPOINT_LOSS
        )
        .then(|| Box::new(Indicator(self.clone(), marker)) as Box<dyn Endpoint>)
    }

    pub(super) fn observe(&self, marker: u8) {
        if marker == SHIFT_BEFORE_RELEASE && self.counters.lock().unwrap()[2] != 0 {
            self.second_control.store(true, super::SeqCst);
        }
    }

    pub(super) fn pin(
        self: &Arc<Self>,
        target: super::InputTarget,
    ) -> host::presentation::feed::TargetPin {
        let control = self.second_control.load(super::SeqCst);
        let window = self.clone();
        Box::new(move |next| {
            window.second_control.load(super::SeqCst) == control
                && next.is_none_or(|point| point == target)
        })
    }

    pub(super) fn snapshot(&self, marker: u8) -> [u8; 5] {
        if matches!(
            marker,
            MARKER
                | 118
                | SHIFT_BEFORE_RELEASE
                | SHIFT_DURING_DELIVERY
                | IDLE_SHIFT
                | IDLE_RECHECK_ERROR
                | IDLE_ENDPOINT_LOSS
        ) {
            let state = *self.counters.lock().unwrap();
            if marker == IDLE_SHIFT && (state[2] != 0 || state[3] != 0) {
                self.second_control.store(true, super::SeqCst);
            }
            // The synthetic picture has one byte per indicator. Keep the
            // complete counters in the worker even across long test runs.
            state.map(|value| value as u8)
        } else {
            [0x71; 5]
        }
    }
}

struct Indicator(Arc<Synthetic>, u8);

impl Endpoint for Indicator {
    fn deliver(&mut self, event: Event) -> Result<bool, ProviderError> {
        let mut state = self.0.counters.lock().unwrap();
        match event {
            Event::Key { code: 4, down } => {
                state[0] += u32::from(down);
                state[2] = u32::from(down);
                if down && self.1 == SHIFT_DURING_DELIVERY {
                    self.0.second_control.store(true, super::SeqCst);
                }
            }
            Event::Button {
                x: 640,
                y: 360,
                button: 1,
                down,
            } => {
                state[1] += 1;
                state[3] = u32::from(down);
            }
            Event::Move { x: 640, y: 360 } => state[1] += 1,
            // A point outside the synthetic center must never get past
            // the worker's hit test. Reject other keys at the endpoint.
            Event::Key { .. } => return Ok(false),
            _ => return Err(ProviderError::Unavailable),
        }
        Ok(true)
    }

    fn recheck_input(&mut self) -> Result<bool, ProviderError> {
        if matches!(self.1, IDLE_RECHECK_ERROR | IDLE_ENDPOINT_LOSS) {
            let state = self.0.counters.lock().unwrap();
            if state[2] != 0 || state[3] != 0 {
                if self.1 == IDLE_ENDPOINT_LOSS {
                    return Ok(false);
                }
                return Err(ProviderError::Unavailable);
            }
        }
        Ok(true)
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        let mut state = self.0.counters.lock().unwrap();
        state[2] = 0;
        state[3] = 0;
        state[4] += 1;
    }
}

pub(super) fn open(
    calls: &Calls,
    host: &mut TestHost,
    owner: &host::Attachment,
    marker: u8,
) -> (
    Feed<impl WindowSource<Encoded = AccessUnit> + use<>>,
    Receiver,
) {
    let offer = calls
        .media
        .offers
        .lock()
        .unwrap()
        .offer(
            host.owned_session().unwrap().generation,
            ApprovalScope::new(owner.id, owner.presentation),
            marker,
        )
        .unwrap();
    let mut feed = host.open_window(owner, offer).unwrap();
    let receiver = feed.subscribe(host, owner).unwrap();
    assert!(!feed.run_due(host).unwrap());
    (feed, receiver)
}

fn picture(
    feed: &mut Feed<impl WindowSource<Encoded = AccessUnit>>,
    host: &mut TestHost,
    receiver: &mut Receiver,
) -> [u8; 5] {
    feed.request_keyframe();
    assert!(!feed.run_due(host).unwrap());
    assert!(feed.run_due(host).unwrap());
    let mut report = [0; 5];
    assert!(
        feed.deliver(host, receiver, |_, _, unit| {
            report.copy_from_slice(unit.bytes.last_chunk::<5>().unwrap());
            true
        })
        .unwrap()
    );
    report
}

pub(super) fn start(
    feed: &mut Feed<impl WindowSource>,
    host: &mut TestHost,
    receiver: &mut Receiver,
    owner: &host::Attachment,
    picture: u64,
) -> (WindowController, SurfaceKey, Link, Input) {
    let (mut client, surface, _) = presented_app(owner.generation, picture, receiver.window_key());
    let pending = Pending::new(&mut client, surface).unwrap();
    let (link, invite) = feed.bind_input(host, receiver, pending.request()).unwrap();
    let input = pending
        .accept(&client, &owner.workspace_token(), invite)
        .unwrap();
    (client, surface, link, input)
}

pub(super) const VIEW: ViewSize = ViewSize {
    width: 640,
    height: 480,
};

#[test]
fn encrypted_downs_reach_the_presented_child_and_release_despite_a_newer_picture() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    let (mut early, surface, _) = presented_app(owner.generation, 1, receiver.window_key());
    let pending = Pending::new(&mut early, surface).unwrap();
    assert!(
        feed.bind_input(&mut host, &mut receiver, pending.request())
            .is_err()
    );
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, surface, link, mut input) =
        start(&mut feed, &mut host, &mut receiver, &owner, 1);
    assert!(matches!(
        feed.bind_input(&mut host, &mut receiver, pending.request()),
        Err(Error::Conflict)
    ));
    // Nightjar is still showing picture 1 when the host sends picture 2.
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let key = client.queue_key(4, true).unwrap();
    let button = client
        .queue_pointer(surface, VIEW, 320., 240., PointerAction::Down(1))
        .unwrap();
    for token in [key, button] {
        let record = input.dispatch(&mut client, token).unwrap();
        assert_eq!(record.len(), 80);
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &record),
            Ok(Outcome::Delivered)
        );
    }
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 1, 1, 1, 0]
    );
    assert_eq!(client.emergency_release().released.len(), 2);
    let release = input.release(&mut client).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &release),
        Ok(Outcome::Released)
    );
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &release)
            .is_err()
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 1, 0, 0, 1]
    );
}

#[test]
fn same_window_focus_shift_refuses_the_key_up_and_keeps_video_alive() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, SHIFT_BEFORE_RELEASE);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, _, link, mut input) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
    for (down, expected) in [(true, Ok(Outcome::Delivered)), (false, Err(Error::Denied))] {
        let token = client.queue_key(4, down).unwrap();
        let packet = input.dispatch(&mut client, token).unwrap();
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &packet),
            expected
        );
    }
    // The endpoint itself would accept either key event. Only the worker's
    // original focus pin can refuse the second one and release the held key.
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 0, 0, 1]
    );
    let release = input.release(&mut client).unwrap();
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &release)
            .is_err()
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 0, 0, 1]
    );
}

#[test]
fn focus_shift_during_key_delivery_retires_the_worker_without_replay() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, SHIFT_DURING_DELIVERY);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, _, link, mut input) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
    let token = client.queue_key(4, true).unwrap();
    let packet = input.dispatch(&mut client, token).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &packet),
        Err(Error::Unavailable)
    );
    assert_eq!(client.emergency_release().released.len(), 1);
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &packet)
            .is_err()
    );
    assert!(feed.run_due(&mut host).is_err());
    assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
    assert_eq!(calls.media.bindings.load(super::SeqCst), 1);
}

#[test]
fn held_button_cannot_cross_controls_of_the_same_approved_window() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, surface, link, mut input) =
        start(&mut feed, &mut host, &mut receiver, &owner, 1);
    for (x, action, result) in [
        (320., PointerAction::Down(1), Ok(Outcome::Delivered)),
        (400., PointerAction::Up(1), Err(Error::Denied)),
    ] {
        let token = client
            .queue_pointer(surface, VIEW, x, 240., action)
            .unwrap();
        let packet = input.dispatch(&mut client, token).unwrap();
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &packet),
            result
        );
    }
    // The test endpoint treats a misdirected up as a fatal worker error.
    // Only the down got through. Drop cleaned up without killing video.
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [0, 1, 0, 0, 1]
    );
}

#[test]
fn failed_order_authentication_or_target_check_releases_only_that_endpoint() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let mut previous = None;
    for case in 0..5 {
        let (mut client, surface, link, mut input) = start(
            &mut feed,
            &mut host,
            &mut receiver,
            &owner,
            u64::from(case) + 1,
        );
        let id = client.queue_key(4, true).unwrap();
        let down = input.dispatch(&mut client, id).unwrap();
        if let Some(old) = previous {
            assert!(
                feed.dispatch_input(&mut host, &receiver, old, &down)
                    .is_err()
            );
        }
        previous = Some(link);
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &down),
            Ok(Outcome::Delivered)
        );
        let bad = match case {
            0 => down.clone(), // replay
            1 => {
                let id = client.queue_key(4, false).unwrap();
                let mut record = input.dispatch(&mut client, id).unwrap();
                record[55] ^= 1;
                record
            }
            2 => {
                let id = client.queue_key(4, false).unwrap();
                let _lost = input.dispatch(&mut client, id).unwrap();
                input.release(&mut client).unwrap()
            }
            3 => {
                let id = client
                    .queue_pointer(surface, VIEW, 319., 240., PointerAction::Move)
                    .unwrap();
                input.dispatch(&mut client, id).unwrap()
            }
            _ => {
                let id = client.queue_key(5, true).unwrap();
                input.dispatch(&mut client, id).unwrap()
            }
        };
        assert!(
            feed.dispatch_input(&mut host, &receiver, link, &bad)
                .is_err()
        );
        assert!(
            feed.dispatch_input(&mut host, &receiver, link, &down)
                .is_err()
        );
        assert_eq!(
            picture(&mut feed, &mut host, &mut receiver),
            [case + 1, 0, 0, 0, case + 1]
        );
    }
}

#[test]
fn viewer_cannot_send_or_inherit_input_when_original_controller_detaches() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let presentation = owner.presentation;
    host.grant(
        "guest",
        host::Permissions {
            viewer: Some(presentation),
            ..Default::default()
        },
    )
    .unwrap();
    let guest = host
        .admit(AttachRequest {
            device: DeviceSession::new("guest", true, true),
            role: host::Role::Viewer,
            path: host::AccessPath::Lan,
            presentation,
        })
        .unwrap();
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    let mut viewer = feed.subscribe(&mut host, &guest).unwrap();
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    assert!(
        feed.deliver(&mut host, &mut viewer, |_, _, _| true)
            .unwrap()
    );
    let (mut wrong, surface, _) = presented_app(owner.generation, 1, receiver.window_key());
    let pending = Pending::new(&mut wrong, surface).unwrap();
    assert!(matches!(
        feed.bind_input(&mut host, &mut viewer, pending.request()),
        Err(Error::Denied)
    ));
    let (mut client, _, link, mut input) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
    let id = client.queue_key(4, true).unwrap();
    let record = input.dispatch(&mut client, id).unwrap();
    assert!(
        feed.dispatch_input(&mut host, &viewer, link, &record)
            .is_err()
    );
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &record),
        Ok(Outcome::Delivered)
    );
    host.disconnect("device").unwrap();
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &record)
            .is_err()
    );
    // The guest still receives video but observes that all keys are up.
    assert_eq!(picture(&mut feed, &mut host, &mut viewer), [1, 0, 0, 0, 1]);
    assert_eq!(calls.media.reaped.load(super::SeqCst), 0);
    host.disconnect("guest").unwrap();
    assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
}

#[test]
fn unsupported_worker_and_future_picture_cannot_enable_input() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, 12);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0x71; 5]);
    let (mut client, surface, _) = presented_app(owner.generation, 1, receiver.window_key());
    let request = Pending::new(&mut client, surface).unwrap().request();
    let mut future = request;
    future.first_picture = 2;
    assert!(matches!(
        feed.bind_input(&mut host, &mut receiver, future),
        Err(Error::Stale)
    ));
    assert!(matches!(
        feed.bind_input(&mut host, &mut receiver, request),
        Err(Error::Unavailable)
    ));
    // No rerouting. The same verified video source is still usable.
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0x71; 5]);
    assert_eq!(calls.media.bindings.load(super::SeqCst), 1);
}

#[test]
fn failed_picture_and_receiver_loss_break_input_continuity() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, surface, link, mut input) =
        start(&mut feed, &mut host, &mut receiver, &owner, 1);
    let key = client.queue_key(4, true).unwrap();
    let record = input.dispatch(&mut client, key).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &record),
        Ok(Outcome::Delivered)
    );
    feed.request_keyframe();
    assert!(!feed.run_due(&mut host).unwrap());
    assert!(feed.run_due(&mut host).unwrap());
    assert!(
        !feed
            .deliver(&mut host, &mut receiver, |_, seq, _| {
                assert_eq!(seq, 2);
                false
            })
            .unwrap()
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 0, 0, 1]
    );
    let release = input.release(&mut client).unwrap();
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &release)
            .is_err()
    );
    let request = Pending::new(&mut client, surface).unwrap().request();
    assert!(matches!(
        feed.bind_input(&mut host, &mut receiver, request),
        Err(Error::Stale)
    ));
    let (mut new_client, _, new_link, mut new_input) =
        start(&mut feed, &mut host, &mut receiver, &owner, 3);
    assert_eq!(feed.disconnect_input(link), Err(Error::Stale));
    let key = new_client.queue_key(4, true).unwrap();
    let record = new_input.dispatch(&mut new_client, key).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, new_link, &record),
        Ok(Outcome::Delivered)
    );
    drop(receiver);
    let mut replacement = feed.subscribe(&mut host, &owner).unwrap();
    assert_eq!(
        picture(&mut feed, &mut host, &mut replacement),
        [2, 0, 0, 0, 2]
    );
    assert!(host.owned_session().is_some());
}

#[test]
fn rejected_record_cannot_mask_an_unconfirmed_release() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, _, link, mut input) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
    let id = client.queue_key(4, true).unwrap();
    let down = input.dispatch(&mut client, id).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &down),
        Ok(Outcome::Delivered)
    );
    // The host rejects a duplicate locally, then needs a worker acknowledgement
    // to know the first key is no longer held. Lose only that acknowledgement.
    calls.media.lose_input_reply.store(true, super::SeqCst);
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &down),
        Err(Error::Unavailable)
    );
    assert!(!calls.media.lose_input_reply.load(super::SeqCst));
    assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
    assert!(feed.run_due(&mut host).is_err());
}

#[test]
fn lost_acknowledgement_retires_the_pipe_without_retrying_input_or_release() {
    for lose_release in [false, true] {
        let (calls, mut host, _, live) = connected();
        let owner = live.attachment;
        let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
        assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
        let (mut client, _, link, mut input) =
            start(&mut feed, &mut host, &mut receiver, &owner, 1);
        let id = client.queue_key(4, true).unwrap();
        let down = input.dispatch(&mut client, id).unwrap();
        let record = if lose_release {
            assert_eq!(
                feed.dispatch_input(&mut host, &receiver, link, &down),
                Ok(Outcome::Delivered)
            );
            input.release(&mut client).unwrap()
        } else {
            down
        };
        calls.media.lose_input_reply.store(true, super::SeqCst);
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &record),
            Err(Error::Unavailable)
        );
        assert!(!calls.media.lose_input_reply.load(super::SeqCst));
        assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
        assert!(
            feed.dispatch_input(&mut host, &receiver, link, &record)
                .is_err()
        );
        assert!(feed.run_due(&mut host).is_err());
        assert_eq!(calls.media.bindings.load(super::SeqCst), 1);
    }
}

#[test]
fn same_owner_and_picture_do_not_make_window_invitations_interchangeable() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    let mut second_receiver = feed.subscribe(&mut host, &owner).unwrap();
    let (mut other, mut other_receiver) = open(&calls, &mut host, &owner, 12);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    assert!(
        feed.deliver(&mut host, &mut second_receiver, |_, seq, _| seq == 1)
            .unwrap()
    );
    assert_eq!(
        picture(&mut other, &mut host, &mut other_receiver),
        [0x71; 5]
    );
    for wrong in [&second_receiver, &other_receiver] {
        let (mut client, surface, _) = presented_app(owner.generation, 1, wrong.window_key());
        let pending = Pending::new(&mut client, surface).unwrap();
        assert!(matches!(
            feed.bind_input(&mut host, &mut receiver, pending.request()),
            Err(Error::Stale)
        ));
        // If a callback substitutes the intended receiver's key, the client
        // still checks the invitation against its original presentation.
        let mut changed = pending.request();
        (changed.window, changed.incarnation) = receiver.window_key();
        let (link, invite) = feed.bind_input(&mut host, &mut receiver, changed).unwrap();
        assert!(matches!(
            pending.accept(&client, &owner.workspace_token(), invite),
            Err(Error::Stale)
        ));
        feed.disconnect_input(link).unwrap();
    }
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [0, 0, 0, 0, 2]
    );
}

#[test]
fn replacing_display_during_delivery_blocks_control_before_success_is_reported() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, _, link, mut input) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
    let id = client.queue_key(4, true).unwrap();
    let record = input.dispatch(&mut client, id).unwrap();
    calls
        .media
        .replace_display_on_match
        .store(true, super::SeqCst);
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &record),
        Err(Error::Unavailable)
    );
    assert!(calls.display_replaced.load(super::SeqCst));
    assert_eq!(host.phase(), host::provider::CoordinatorPhase::Blocked);
    assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
    assert!(feed.run_due(&mut host).is_err());
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &record)
            .is_err()
    );
}

#[test]
fn live_owner_loss_fences_in_flight_input_without_another_video_poll() {
    #[derive(Clone, Copy)]
    enum Loss {
        Revoke,
        Disconnect,
        Detach,
        Handoff,
        Lock,
        Heartbeat,
    }
    for (loss, lose_release) in [
        (Loss::Revoke, false),
        (Loss::Revoke, true),
        (Loss::Disconnect, false),
        (Loss::Disconnect, true),
        (Loss::Detach, true),
        (Loss::Handoff, false),
        (Loss::Handoff, true),
        (Loss::Lock, false),
        (Loss::Lock, true),
        (Loss::Heartbeat, false),
    ] {
        let (calls, mut host, _, live) = connected();
        let owner = live.attachment;
        let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
        assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
        let (mut client, _, link, mut input) =
            start(&mut feed, &mut host, &mut receiver, &owner, 1);
        let id = client.queue_key(4, true).unwrap();
        let down = input.dispatch(&mut client, id).unwrap();
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &down),
            Ok(Outcome::Delivered)
        );
        let id = client.queue_key(4, false).unwrap();
        let delayed = input.dispatch(&mut client, id).unwrap();
        calls
            .media
            .lose_input_reply
            .store(lose_release, super::SeqCst);
        let result = match loss {
            Loss::Revoke => host.revoke(&owner.device).map(|_| ()),
            Loss::Disconnect => host.disconnect(&owner.device).map(|_| ()),
            Loss::Detach => host.detach().map(|_| ()),
            Loss::Lock => host.on_local_lock().map(|_| ()),
            Loss::Heartbeat => {
                calls.heartbeat_lost.store(true, super::SeqCst);
                assert!(host.recheck_isolation().is_err());
                Ok(())
            }
            Loss::Handoff => {
                host.grant(
                    "second",
                    host::Permissions {
                        viewer: Some(owner.presentation),
                        control: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                host.handoff_control(
                    &owner,
                    AttachRequest {
                        device: DeviceSession::new("second", true, true),
                        role: host::Role::Control,
                        path: host::AccessPath::Lan,
                        presentation: owner.presentation,
                    },
                )
                .map(|live| assert_eq!(live.attachment.device, "second"))
            }
        };
        if lose_release {
            assert!(matches!(
                result,
                Err(host::provider::CoordinatorError::CleanupFailed(_))
            ));
            assert!(!calls.media.lose_input_reply.load(super::SeqCst));
            assert_eq!(host.phase(), host::provider::CoordinatorPhase::Blocked);
            assert!(host.workstation().unwrap().owner().is_none());
            assert!(host.published_frame().is_none());
            assert!(host.owned_session().is_some());
            assert!(host.has_pending_cleanup());
        } else {
            result.unwrap();
        }
        assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &delayed),
            Err(Error::Stale)
        );
        assert_eq!(feed.disconnect_input(link), Err(Error::Stale));
    }
}

#[test]
fn nightjar_reassembles_encrypted_video_before_and_after_ordered_worker_input() {
    use super::{FRAME_LEN, VideoEvent, VideoPacketizer, video_receiver};
    use nightjar_policy::workstation::windows::SurfaceFrame;
    use std::io::{Read, Write};

    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    let (mut client, surface, stamp) =
        super::super::super::windows::attached_app(owner.generation, receiver.window_key());
    assert!(matches!(
        Pending::new(&mut client, surface),
        Err(Error::Stale)
    ));

    // The test fixture shares the subscription descriptor and media key
    // directly. Derive the picture number and indicator only from the actual
    // Nightjar output, never from the worker acknowledgement.
    let key = [73; 16];
    let mut sender = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 0,
        min_fec: 0,
        key: Some(key),
    };
    let mut decoder = video_receiver(key);
    let mut present =
        |client: &mut WindowController, member: &host::Attachment, seq: u64, unit: &AccessUnit| {
            assert!(member == &owner && unit.idr);
            let mut events = Vec::new();
            let packets = sender
                .encode(&unit.bytes, unit.idr, seq as u32 * 1500, 1000)
                .unwrap();
            assert!(packets.len() > 1);
            for packet in packets {
                decoder.receive(&packet, seq * 16_666, &mut events);
            }
            let mut pictures = events.iter().filter_map(|event| match event {
                VideoEvent::Frame(frame) => Some(frame),
                _ => None,
            });
            let frame = pictures.next().expect("missing Nightjar picture");
            assert!(pictures.next().is_none());
            assert_eq!(u64::from(frame.number), seq);
            let data = frame.data();
            assert!(data[FRAME_LEN..].iter().all(|&b| b == 0));
            client
                .accept_surface_frame(SurfaceFrame {
                    stamp,
                    surface,
                    snapshot_revision: 1,
                    revision: u64::from(frame.number),
                })
                .unwrap();
            <[u8; 5]>::try_from(&data[FRAME_LEN - 5..FRAME_LEN]).unwrap()
        };

    // One 80-byte record fits in an empty anonymous pipe on both platforms.
    let (mut inbound, mut outbound) = std::io::pipe().unwrap();
    let mut transport = |record: &[u8]| {
        assert_eq!(record.len(), 80);
        // Packet boundaries are absent on the ordered return stream.
        outbound.write_all(&record[..13]).unwrap();
        outbound.write_all(&record[13..]).unwrap();
        let mut bytes = [0; 80];
        inbound.read_exact(&mut bytes).unwrap();
        bytes
    };

    assert!(!feed.run_due(&mut host).unwrap());
    assert!(feed.run_due(&mut host).unwrap());
    assert!(
        feed.deliver(&mut host, &mut receiver, |member, seq, unit| {
            assert_eq!(present(&mut client, member, seq, unit), [0; 5]);
            true
        })
        .unwrap()
    );
    let pending = Pending::new(&mut client, surface).unwrap();
    let (link, invite) = feed
        .bind_input(&mut host, &mut receiver, pending.request())
        .unwrap();
    let mut input = pending
        .accept(&client, &owner.workspace_token(), invite)
        .unwrap();
    let id = client.queue_key(4, true).unwrap();
    let down = transport(&input.dispatch(&mut client, id).unwrap());
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &down),
        Ok(Outcome::Delivered)
    );
    for (release_pending, expected) in [
        (false, [1, 0, 1, 0, 0]),
        (true, [1, 0, 1, 0, 0]),
        (false, [1, 0, 0, 0, 1]),
    ] {
        feed.request_keyframe();
        assert!(!feed.run_due(&mut host).unwrap());
        if release_pending {
            // Close the route while encode is pending. The media pipe's
            // request sequence advances, but the pending image keeps its ID.
            let release = transport(&input.release(&mut client).unwrap());
            assert_eq!(
                feed.dispatch_input(&mut host, &receiver, link, &release),
                Ok(Outcome::Released)
            );
        }
        assert!(feed.run_due(&mut host).unwrap());
        assert!(
            feed.deliver(&mut host, &mut receiver, |member, seq, unit| {
                assert_eq!(present(&mut client, member, seq, unit), expected);
                true
            })
            .unwrap()
        );
    }
}

#[test]
fn old_presented_picture_expires_after_128_newer_deliveries() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, _, link, mut input) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
    // Keep Nightjar's first picture displayed as the host continues sending.
    for _ in 0..127 {
        assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    }
    let id = client.queue_key(4, true).unwrap();
    let down = input.dispatch(&mut client, id).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &down),
        Ok(Outcome::Delivered)
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 1, 0, 0]
    );
    let id = client.queue_key(4, true).unwrap();
    let repeat = input.dispatch(&mut client, id).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &repeat),
        Err(Error::Stale)
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 0, 0, 1]
    );
}

#[test]
fn tls_input_rechecks_focus_and_unwinds_an_unacknowledged_endpoint() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let mut tls = super::super::binding::Connection::new(&owner);
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, surface, _) = presented_app(owner.generation, 1, receiver.window_key());
    let begin = |client: &mut WindowController, tls: &mut super::super::binding::Connection| {
        Pending::new(client, surface)
            .unwrap()
            .negotiate(client, &mut tls.client)
            .unwrap()
    };
    let (_, req) = begin(&mut client, &mut tls);
    let record = tls.send_to_server(&req);
    assert!(matches!(
        feed.bind_input_tls(&mut host, &mut receiver, &mut tls.server, &record, |_| {
            false
        }),
        Err(Error::Unavailable)
    ));

    let (pending, req) = begin(&mut client, &mut tls);
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            feed.bind_input_tls(&mut host, &mut receiver, s, r, send)
        })
        .unwrap();
    client.emergency_release();
    assert!(pending.accept(&client, &mut tls.client, &reply).is_err());
    feed.disconnect_input(link).unwrap();
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [0, 0, 0, 0, 2]
    );

    let (pending, req) = begin(&mut client, &mut tls);
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            feed.bind_input_tls(&mut host, &mut receiver, s, r, send)
        })
        .unwrap();
    let mut input = pending.accept(&client, &mut tls.client, &reply).unwrap();
    let key = client.queue_key(4, true).unwrap();
    let record = input.dispatch(&mut client, key).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &tls.send_to_server(&record)),
        Ok(Outcome::Delivered)
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 1, 0, 2]
    );
    let record = input.release(&mut client).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &tls.send_to_server(&record)),
        Ok(Outcome::Released)
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 0, 0, 3]
    );
}

#[test]
fn tls_connection_loss_clears_the_local_held_key_and_retires_the_worker_route() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let mut tls = super::super::binding::Connection::new(&owner);
    let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
    assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
    let (mut client, surface, _) = presented_app(owner.generation, 1, receiver.window_key());
    let (pending, req) = Pending::new(&mut client, surface)
        .unwrap()
        .negotiate(&client, &mut tls.client)
        .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            feed.bind_input_tls(&mut host, &mut receiver, s, r, send)
        })
        .unwrap();
    let mut input = pending.accept(&client, &mut tls.client, &reply).unwrap();
    let key = client.queue_key(4, true).unwrap();
    let record = input.dispatch(&mut client, key).unwrap();
    assert_eq!(
        feed.dispatch_input(&mut host, &receiver, link, &record),
        Ok(Outcome::Delivered)
    );
    assert_eq!(
        picture(&mut feed, &mut host, &mut receiver),
        [1, 0, 1, 0, 0]
    );
    let delayed = client.queue_key(4, false).unwrap();
    let client_id = tls.client.connection_id();
    let server_id = tls.server.connection_id();
    drop(tls);
    assert!(input.dispatch(&mut client, delayed).is_err());
    assert!(!client.controller_lost(&client_id).is_empty());
    assert_eq!(client.queued_len(), 0);
    assert!(client.held_inputs().is_empty());
    assert!(host.controller_lost(&server_id).unwrap().release_input);
    assert!(feed.disconnect_input(link).is_err());
    assert!(
        feed.dispatch_input(&mut host, &receiver, link, &record)
            .is_err()
    );
}

#[test]
fn dropped_receiver_or_feed_preserves_a_failed_release_until_the_coordinator_checks() {
    for drop_receiver in [true, false] {
        for lost in [false, true] {
            let (calls, mut host, _, live) = connected();
            let owner = live.attachment;
            let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
            assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
            let (mut client, _, link, mut keys) =
                start(&mut feed, &mut host, &mut receiver, &owner, 1);
            let down = client.queue_key(4, true).unwrap();
            let record = keys.dispatch(&mut client, down).unwrap();
            assert_eq!(
                feed.dispatch_input(&mut host, &receiver, link, &record),
                Ok(Outcome::Delivered)
            );
            calls.media.lose_input_reply.store(lost, super::SeqCst);
            if drop_receiver {
                drop(receiver);
            } else {
                drop(feed);
            }
            assert!(!calls.media.lose_input_reply.load(super::SeqCst));
            if lost {
                assert!(host.published_frame().is_none());
                assert!(host.queue(&owner, host::ActionKind::Input).is_err());
                assert_eq!(host.phase(), host::provider::CoordinatorPhase::Blocked);
                assert!(host.workstation().unwrap().owner().is_none());
                assert_eq!(calls.media.reaped.load(super::SeqCst), 1);
            } else {
                let act = host.queue(&owner, host::ActionKind::Input).unwrap();
                assert_eq!(host.dispatch(act), Ok(host::ActionKind::Input));
                assert!(host.published_frame().is_some());
            }
        }
    }
}

#[test]
fn receiver_loss_while_waiting_for_audio_or_clipboard_prevents_local_io() {
    use super::super::clipboard::{client_for, rev};
    use super::SeqCst;
    use nightjar_core::{
        work_audio::{self, Block, Direction},
        work_clipboard::{self, Access, Format, Item},
    };

    // The policy has already dispatched the request. Drop the receiver
    // inside the worker, just before it would read or write local data.
    enum Operation {
        Copy,
        Paste,
        Audio(Direction),
    }
    for op in [
        Operation::Copy,
        Operation::Paste,
        Operation::Audio(Direction::Playback),
        Operation::Audio(Direction::Microphone),
    ] {
        let (calls, mut host, _, live) = connected();
        let owner = live.attachment;
        let mut grant = host
            .workstation()
            .unwrap()
            .permissions(&owner.device)
            .unwrap()
            .clone();
        grant.peripherals.extend([
            host::PeripheralClass::Playback,
            host::PeripheralClass::Microphone,
        ]);
        grant.clipboard_read = true;
        grant.clipboard_write = true;
        host.grant(&owner.device, grant).unwrap();
        let (mut feed, mut receiver) = open(&calls, &mut host, &owner, MARKER);
        assert_eq!(picture(&mut feed, &mut host, &mut receiver), [0; 5]);
        let (mut client, _, link, mut keys) = start(&mut feed, &mut host, &mut receiver, &owner, 1);
        let id = client.queue_key(4, true).unwrap();
        let record = keys.dispatch(&mut client, id).unwrap();
        assert_eq!(
            feed.dispatch_input(&mut host, &receiver, link, &record),
            Ok(Outcome::Delivered)
        );
        let (mut session, stamp) = client_for(&host, &owner);
        calls.media.lose_input_reply.store(true, SeqCst);
        if let Operation::Audio(direction) = op {
            let pending = work_audio::Pending::new(&mut session, stamp, direction).unwrap();
            let (link, invite) = host.bind_audio(&owner, pending.request()).unwrap();
            let mut audio = pending
                .accept(&session, &owner.workspace_token(), invite)
                .unwrap();
            *calls.audio.at_delivery.lock().unwrap() = Some(Box::new(move || drop(receiver)));
            match direction {
                Direction::Playback => assert!(host.playback(&owner, link).is_err()),
                Direction::Microphone => {
                    let bytes = audio
                        .microphone(&session, || Block::new(direction, &[-312; 240]))
                        .unwrap();
                    assert!(host.microphone(&owner, link, &bytes).is_err());
                }
            }
        } else {
            let binding = session.begin_clipboard(stamp).unwrap();
            let pending = work_clipboard::Pending::new(
                &session,
                binding,
                Access {
                    read: true,
                    write: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let (link, invite) = host.bind_clipboard(&owner, pending.request()).unwrap();
            let mut clipboard = pending
                .accept(&session, &owner.workspace_token(), invite, rev(1))
                .unwrap();
            calls.board.lock().unwrap().at_access = Some(Box::new(move |_| drop(receiver)));
            let item = Item::Text("synthetic".into());
            if matches!(op, Operation::Copy) {
                let revision = calls.board.lock().unwrap().put(item);
                assert!(
                    host.copy_clipboard(&owner, link, revision, Format::Text)
                        .is_err()
                );
            } else {
                let bytes = clipboard
                    .copy(&session, rev(2), Format::Text, |_, _| Ok(item))
                    .unwrap();
                assert!(host.paste_clipboard(&owner, link, rev(1), &bytes).is_err());
            }
        }
        assert!(!calls.media.lose_input_reply.load(SeqCst));
        let board = calls.board.lock().unwrap();
        assert_eq!(
            board.current(),
            if matches!(op, Operation::Copy) {
                rev(2)
            } else {
                rev(1)
            }
        );
        assert_eq!(board.reads, 0);
        assert_eq!(calls.audio.reads.load(SeqCst), 0);
        assert_eq!(calls.audio.writes.load(SeqCst), 0);
        assert_eq!(host.phase(), host::provider::CoordinatorPhase::Blocked);
    }
}
