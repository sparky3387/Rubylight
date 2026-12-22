//! Boundary and retirement tests for the private worker transport.

use super::*;
use std::{cell::RefCell, rc::Rc};

#[test]
fn approvals_are_one_use_and_cannot_move_across_pipes_sessions_or_presentations() {
    let mut offers = Offers::default();
    let publisher = AttachmentId(Uuid::new_v4());
    let presentation = PresentationId::new();
    let scope = ApprovalScope::new(publisher, presentation);
    assert!(Selection::new(1, ApprovalScope([0; 16])).is_err());
    let id = offers.offer(1, scope, 42).unwrap();
    let other = offers.offer(2, scope, 74).unwrap();
    assert!(Binding::new(1, id, [0; 16]).is_err());
    assert!(Binding::new(1, other, [3; 16]).is_err());
    assert!(Binding::new(0, id, [3; 16]).is_err());
    assert!(!id.matches(1, ApprovalScope::new(publisher, PresentationId::new())));
    assert!(!id.matches(
        1,
        ApprovalScope::new(AttachmentId(Uuid::new_v4()), presentation)
    ));
    let mut changed = id;
    changed.scope = ApprovalScope([1; 16]);
    assert!(offers.claim(changed).is_err());
    let first = Binding::new(1, id, [3; 16]).unwrap();
    let second = Binding::new(1, id, [4; 16]).unwrap();
    assert!(first.key() != second.key());
    let for_app = id.for_application(42.try_into().unwrap());
    assert!(offers.claim(for_app).is_err());
    let bound = Binding::new(1, for_app, [3; 16]).unwrap();
    assert!(first.key() != bound.key());
    let port = Inbox::default();
    let mut worker = Worker::new(port.clone(), bound, Pending).unwrap();
    assert!(!worker.withdraw_application(43));
    assert_eq!(Rc::strong_count(&port.0), 2);
    assert!(worker.withdraw_application(42));
    assert_eq!(Rc::strong_count(&port.0), 1);
    assert!(worker.pump().is_err());
    assert_eq!(offers.claim(id).unwrap(), 42);
    assert!(offers.claim(id).is_err());
    offers.pending.get_mut(&other).unwrap().0 = Instant::now();
    assert!(offers.claim(other).is_err());
    for i in 0..16 {
        offers.offer(1, scope, i).unwrap();
    }
    assert!(offers.offer(1, scope, 123).is_err());
    offers.clear();
    assert!(offers.offer(1, scope, 123).is_ok());
}

#[derive(Default, Clone)]
struct Inbox(Rc<RefCell<Option<Vec<u8>>>>);
impl Port for Inbox {
    fn try_send(&mut self, data: &[u8]) -> Result<bool> {
        assert!(self.0.borrow_mut().replace(data.to_owned()).is_none());
        Ok(true)
    }
    fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.0.borrow_mut().take())
    }
}

struct Pending;
impl WindowSource for Pending {
    type Image = ();
    type Encoded = Vec<u8>;
    fn stream_format(&self) -> Result<super::super::feed::StreamFormat> {
        super::super::feed::StreamFormat::new(59_940, 6000, true)
    }
    fn capture_lead(&self) -> Duration {
        Duration::from_millis(50)
    }
    fn recheck(&mut self) -> Result<()> {
        Ok(())
    }
    fn acquire(&mut self) -> Result<Option<(Instant, ())>> {
        Ok(Some((Instant::now(), ())))
    }
    fn encode(&mut self, _image: (), _key: bool, _rate: u32) -> Result<Output<Vec<u8>>> {
        Ok(Output::Pending)
    }
    fn poll(&mut self) -> Result<Output<Vec<u8>>> {
        Ok(Output::Pending)
    }
}

fn unbound() -> (Worker<Inbox, Pending>, Inbox, [u8; 16]) {
    let port = Inbox::default();
    let binding = Binding::new(
        5,
        Selection::new(5, ApprovalScope([9; 16])).unwrap(),
        [64; 16],
    )
    .unwrap();
    (
        Worker::new(port.clone(), binding, Pending).unwrap(),
        port,
        binding.key(),
    )
}

fn fixture() -> (Worker<Inbox, Pending>, Inbox, [u8; 16]) {
    let (mut worker, mut port, key) = unbound();
    port.try_send(&encode(key, 1, Request::Describe {}).unwrap())
        .unwrap();
    assert!(worker.pump().unwrap());
    let reply = port.try_receive().unwrap().unwrap();
    assert!(matches!(
        decode::<Reply>(key, 1, &reply),
        Ok(Reply::Format {
            rate_millihz: 59_940,
            bitrate_kbps: 6000,
            full_chroma: true,
            capture_lead_ns: 50_000_000,
            window: None,
        })
    ));
    (worker, port, key)
}

#[test]
fn format_is_mandatory_once_and_never_chosen_by_the_caller() {
    let (mut worker, mut port, key) = unbound();
    port.try_send(&encode(key, 1, Request::Acquire {}).unwrap())
        .unwrap();
    assert!(worker.pump().is_err());
    let (mut worker, mut port, key) = fixture();
    port.try_send(&encode(key, 2, Request::Describe {}).unwrap())
        .unwrap();
    assert!(worker.pump().is_err());
    let (mut worker, mut port, key) = unbound();
    let mut body: serde_json::Value =
        serde_json::from_slice(&encode(key, 1, Request::Describe {}).unwrap()).unwrap();
    body["body"]["rate_millihz"] = 120_000.into();
    port.try_send(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(worker.pump().is_err());
}

fn submit(image: u64) -> Request {
    Request::Encode {
        image,
        keyframe: true,
        bitrate_kbps: 6000,
    }
}

#[test]
fn target_queries_have_no_action_payload_and_require_a_completed_picture() {
    for target in [
        InputTarget::Keyboard {},
        InputTarget::Pointer { x: 120, y: 80 },
    ] {
        let (mut worker, mut port, key) = fixture();
        let request = Request::ObserveTarget { image: 2, target };
        let bytes = encode(key, 2, request).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for field in ["button", "key", "text", "down", "window", "pid", "activate"] {
            let mut action = value.clone();
            action["body"]["target"][field] = 1.into();
            assert!(decode::<Request>(key, 2, &serde_json::to_vec(&action).unwrap()).is_err());
        }
        port.try_send(&bytes).unwrap();
        assert!(worker.pump().is_err());
        assert!(port.try_receive().unwrap().is_none());
    }
}

#[test]
fn game_audio_cannot_choose_an_endpoint_or_precede_a_picture() {
    let (mut worker, mut port, key) = fixture();
    let data = encode(
        key,
        2,
        Request::GameAudio {
            image: 2,
            packet_ms: 10,
            high_quality: false,
        },
    )
    .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(value["body"]["packet_ms"], 10);
    for field in ["pid", "microphone", "window", "device", "endpoint", "mix"] {
        let mut action = value.clone();
        action["body"][field] = 1.into();
        assert!(decode::<Request>(key, 2, &serde_json::to_vec(&action).unwrap()).is_err());
    }
    let mut missing = value;
    missing["body"].as_object_mut().unwrap().remove("packet_ms");
    assert!(decode::<Request>(key, 2, &serde_json::to_vec(&missing).unwrap()).is_err());
    port.try_send(&data).unwrap();
    assert!(worker.pump().is_err());
    assert!(port.try_receive().unwrap().is_none());
}

#[test]
fn input_cannot_target_another_window_or_precede_a_picture() {
    for request in [
        Request::OpenInput { image: 2 },
        Request::SendInput {
            stream: 1,
            image: 2,
            event: [0; 16],
        },
        Request::CheckInput { stream: 1 },
        Request::CloseInput { stream: 1 },
    ] {
        let (mut worker, mut port, key) = fixture();
        let data = encode(key, 2, request).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&data).unwrap();
        for field in ["pid", "window", "target", "text", "clipboard", "activate"] {
            let mut action = value.clone();
            action["body"][field] = 1.into();
            assert!(decode::<Request>(key, 2, &serde_json::to_vec(&action).unwrap()).is_err());
        }
        port.try_send(&data).unwrap();
        assert!(worker.pump().is_err());
        assert!(worker.pump().is_err());
        assert!(port.try_receive().unwrap().is_none());
    }
}

#[test]
fn partial_or_misordered_control_permanently_closes_the_worker() {
    for case in 0..8 {
        let (mut worker, mut port, key) = fixture();
        let mut frame = encode(key, 2, Request::Acquire {}).unwrap();
        match case {
            0 => frame.truncate(frame.len() - 1),
            1 => frame = encode(key, 3, Request::Acquire {}).unwrap(),
            2 => frame = encode([0; 16], 2, Request::Acquire {}).unwrap(),
            3 => frame = vec![0; MAX_CONTROL + 1],
            4 => frame = encode(key, 2, submit(2)).unwrap(),
            5 => frame = encode(key, 2, Request::Poll { image: 2 }).unwrap(),
            6 | 7 => {
                let mut value: serde_json::Value = serde_json::from_slice(&frame).unwrap();
                if case == 6 {
                    value["version"] = 2.into();
                } else {
                    value["body"]["window"] = 1.into();
                }
                frame = serde_json::to_vec(&value).unwrap();
            }
            _ => unreachable!(),
        }
        port.try_send(&frame).unwrap();
        assert!(worker.pump().is_err(), "case {case}");
        assert!(port.try_receive().unwrap().is_none());
        assert!(worker.pump().is_err());
    }
}

#[test]
fn refreshing_a_static_window_discards_queued_pixels_and_never_interrupts_encoding() {
    for pending in [false, true] {
        let (mut worker, mut port, key) = fixture();
        port.try_send(&encode(key, 2, Request::Acquire {}).unwrap())
            .unwrap();
        assert!(worker.pump().unwrap());
        assert!(matches!(
            decode::<Reply>(key, 2, &port.try_receive().unwrap().unwrap()),
            Ok(Reply::Captured { .. })
        ));
        if pending {
            port.try_send(&encode(key, 3, submit(2)).unwrap()).unwrap();
            assert!(worker.pump().unwrap());
            assert!(matches!(
                decode::<Reply>(key, 3, &port.try_receive().unwrap().unwrap()),
                Ok(Reply::Pending { image: 2 })
            ));
        }
        let sequence = if pending { 4 } else { 3 };
        port.try_send(&encode(key, sequence, Request::RefreshCapture {}).unwrap())
            .unwrap();
        if !pending {
            assert!(worker.pump().unwrap());
            assert!(matches!(
                decode::<Reply>(key, 3, &port.try_receive().unwrap().unwrap()),
                Ok(Reply::Refreshed {})
            ));
            port.try_send(&encode(key, 4, submit(2)).unwrap()).unwrap();
        }
        assert!(worker.pump().is_err());
        assert!(port.try_receive().unwrap().is_none());
    }
}

#[test]
fn no_replay_replacement_or_other_ticket_while_encoding() {
    for case in 0..6 {
        let (mut worker, mut port, key) = fixture();
        port.try_send(&encode(key, 2, Request::Acquire {}).unwrap())
            .unwrap();
        assert!(worker.pump().unwrap());
        let reply = port.try_receive().unwrap().unwrap();
        assert!(matches!(
            decode::<Reply>(key, 2, &reply),
            Ok(Reply::Captured { .. })
        ));
        assert!(decode::<Reply>(key, 3, &reply).is_err());
        assert!(decode::<Reply>([0; 16], 2, &reply).is_err());
        if case < 2 {
            port.try_send(&encode(key, 3, submit(2)).unwrap()).unwrap();
            assert!(worker.pump().unwrap());
            let reply = port.try_receive().unwrap().unwrap();
            assert!(matches!(
                decode::<Reply>(key, 3, &reply),
                Ok(Reply::Pending { image: 2 })
            ));
        }
        let bytes = match case {
            0 => encode(key, 4, Request::Acquire {}),
            1 => encode(key, 4, Request::Poll { image: 4 }),
            2 => encode(key, 2, Request::Acquire {}),
            3 => encode(key, 3, submit(3)),
            _ => encode(
                key,
                3,
                Request::Encode {
                    image: 2,
                    keyframe: false,
                    bitrate_kbps: if case == 4 { 0 } else { 6001 },
                },
            ),
        }
        .unwrap();
        port.try_send(&bytes).unwrap();
        assert!(worker.pump().is_err());
        assert!(port.try_receive().unwrap().is_none());
        assert!(worker.pump().is_err());
    }
}

#[test]
fn route_loss_or_worker_retirement_stops_both_directions_permanently() {
    use std::cell::Cell;
    let inbox = Inbox::default();
    assert!(WatchedPort::new(inbox.clone(), || false).is_err());
    let live = Rc::new(Cell::new(true));
    let watch = Rc::downgrade(&live);
    let mut pipe = WatchedPort::new(inbox.clone(), move || {
        watch.upgrade().is_some_and(|ok| ok.get())
    })
    .unwrap();
    assert!(pipe.try_send(b"one").unwrap());
    live.set(false);
    assert!(pipe.try_receive().is_err());
    live.set(true);
    assert!(pipe.try_send(b"two").is_err());
    assert_eq!(inbox.0.borrow().as_deref(), Some(b"one".as_slice()));

    let watch = Rc::downgrade(&live);
    let mut second = WatchedPort::new(inbox, move || watch.upgrade().is_some()).unwrap();
    drop(live);
    assert!(second.try_receive().is_err());
}

#[test]
fn notification_during_receive_or_between_fragments_cannot_deliver_a_complete_picture() {
    use std::cell::Cell;
    // The local check succeeds at bind and before reading, then fails
    // before the request can reach the source.
    let checks = Cell::new(0);
    let mut inbound = Inbox::default();
    inbound.try_send(b"pending request").unwrap();
    let mut pipe = WatchedPort::new(inbound, move || {
        checks.set(checks.get() + 1);
        checks.get() < 3
    })
    .unwrap();
    assert!(pipe.try_receive().is_err());

    let live = Rc::new(Cell::new(true));
    let watch = live.clone();
    let mut inbox = Inbox::default();
    let mut pipe = WatchedPort::new(inbox.clone(), move || watch.get()).unwrap();
    let mut delivered = Vec::new();
    let data = vec![0x5a; 100_000];
    let sent = fragments::send([12; 16], 9, &data, |part| {
        require(pipe.try_send(part)?)?;
        delivered.push(inbox.try_receive()?.unwrap());
        live.set(false);
        Ok(())
    });
    assert!(sent.is_err());
    assert_eq!(delivered.len(), 1);
    let mut messages = delivered.into_iter();
    assert!(
        fragments::receive([12; 16], 9, data.len(), || messages
            .next()
            .ok_or(ProviderError::Unavailable))
        .is_err()
    );
}

#[test]
fn display_query_requires_description_and_approved_window() {
    for (sequence, (mut worker, mut port, key)) in [(1, unbound()), (2, fixture())] {
        let request = encode(key, sequence, Request::WorkspaceDisplays {}).unwrap();
        port.try_send(&request).unwrap();
        assert!(worker.pump().is_err());
        assert!(port.try_receive().unwrap().is_none());
        assert!(worker.pump().is_err());
    }
}

#[test]
fn maximum_topology_fits_control_envelope_and_uses_canonical_encoding() {
    use rubylight_native_api::workspace::{Display, Layout, MAX_DISPLAYS};
    let template = Layout::single_display(1920, 1080).displays[0];
    let displays: Vec<_> = (0..MAX_DISPLAYS)
        .map(|i| Display {
            id: u64::MAX - i as u64,
            x: i as i32 * 1920,
            primary: i == 0,
            ..template
        })
        .collect();
    let expected = Topology::new(&displays).unwrap();
    let key = [255; 16];
    let message = encode(
        key,
        u64::MAX,
        Reply::WorkspaceDisplays {
            topology: hex::encode(expected.encode()),
        },
    )
    .unwrap();
    let Reply::WorkspaceDisplays { topology } = decode::<Reply>(key, u64::MAX, &message).unwrap()
    else {
        panic!()
    };
    assert_eq!(topology.len(), Topology::MAX_BYTES * 2);
    assert!(decode_topology(&topology).unwrap() == expected);
    for invalid in [
        topology.to_uppercase(),
        topology[1..].into(),
        topology[2..].into(),
        format!("{topology}00"),
        "g0".into(),
    ] {
        assert!(decode_topology(&invalid).is_err());
    }
}

#[test]
fn cold_encode_timeout_budget_and_reply_deadline_tolerate_slow_hardware_init() {
    assert!(WAIT >= Duration::from_secs(5));
    assert!(ENCODE_WAIT >= Duration::from_secs(10));
    assert!(CAPTURE_MAX_AGE <= WAIT);

    struct SlowColdEncoder;
    impl WindowSource for SlowColdEncoder {
        type Image = ();
        type Encoded = Vec<u8>;
        fn stream_format(&self) -> Result<super::super::feed::StreamFormat> {
            super::super::feed::StreamFormat::new(60_000, 10_000, false)
        }
        fn recheck(&mut self) -> Result<()> {
            Ok(())
        }
        fn acquire(&mut self) -> Result<Option<(Instant, ())>> {
            Ok(Some((Instant::now(), ())))
        }
        fn encode(&mut self, _: (), _: bool, _: u32) -> Result<Output<Vec<u8>>> {
            std::thread::sleep(Duration::from_millis(20));
            Ok(Output::Whole {
                data: vec![0xaa, 0xbb, 0xcc, 0xdd],
                independent: true,
            })
        }
        fn poll(&mut self) -> Result<Output<Vec<u8>>> {
            Ok(Output::Pending)
        }
    }

    #[derive(Default, Clone)]
    struct QueuePort {
        inbound: Rc<RefCell<std::collections::VecDeque<Vec<u8>>>>,
        outbound: Rc<RefCell<std::collections::VecDeque<Vec<u8>>>>,
    }
    impl Port for QueuePort {
        fn try_send(&mut self, data: &[u8]) -> Result<bool> {
            self.outbound.borrow_mut().push_back(data.to_owned());
            Ok(true)
        }
        fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.inbound.borrow_mut().pop_front())
        }
    }

    let port = QueuePort::default();
    let binding = Binding::new(
        9,
        Selection::new(9, ApprovalScope([7; 16])).unwrap(),
        [11; 16],
    )
    .unwrap();
    let key = binding.key();
    let mut worker = Worker::new(port.clone(), binding, SlowColdEncoder).unwrap();
    port.inbound
        .borrow_mut()
        .push_back(encode(key, 1, Request::Describe {}).unwrap());
    assert!(worker.pump().unwrap());
    let _ = port.outbound.borrow_mut().pop_front().unwrap();

    port.inbound
        .borrow_mut()
        .push_back(encode(key, 2, Request::Acquire {}).unwrap());
    assert!(worker.pump().unwrap());
    assert!(matches!(
        decode::<Reply>(key, 2, &port.outbound.borrow_mut().pop_front().unwrap()),
        Ok(Reply::Captured { .. })
    ));

    port.inbound
        .borrow_mut()
        .push_back(encode(key, 3, submit(2)).unwrap());
    assert!(worker.pump().unwrap());
    let header = port.outbound.borrow_mut().pop_front().unwrap();
    assert!(matches!(
        decode::<Reply>(key, 3, &header),
        Ok(Reply::Picture {
            image: 2,
            length: 4,
            independent: true
        })
    ));
    let payload = fragments::receive(key, 3, 4, || {
        port.outbound
            .borrow_mut()
            .pop_front()
            .ok_or(ProviderError::Unavailable)
    })
    .unwrap();
    assert_eq!(payload, [0xaa, 0xbb, 0xcc, 0xdd]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkFault {
    None,
    DropOnAcquire,
    DropOnEncode,
    DropOnPoll,
}

struct CountingState {
    checks: usize,
    workspace_reads: usize,
    acquires: usize,
    encodes: usize,
    polls: usize,
    alive: bool,
    fault: WorkFault,
    drift: bool,
}

impl CountingState {
    fn new() -> Self {
        Self {
            checks: 0,
            workspace_reads: 0,
            acquires: 0,
            encodes: 0,
            polls: 0,
            alive: true,
            fault: WorkFault::None,
            drift: false,
        }
    }
}

struct CountingSource {
    state: Rc<RefCell<CountingState>>,
    window: bool,
}

impl CountingSource {
    fn new(state: Rc<RefCell<CountingState>>, window: bool) -> Self {
        Self { state, window }
    }
}

fn counting_topology(offset: i32) -> Topology {
    use rubylight_native_api::workspace::Layout;
    let mut display = Layout::single_display(1920, 1080).displays[0];
    display.x = offset;
    Topology::new(&[display]).unwrap()
}

fn counting_stream(window: bool) -> super::super::feed::StreamFormat {
    let format = super::super::feed::StreamFormat::new(60_000, 6000, false).unwrap();
    if !window {
        return format;
    }
    use super::super::feed::video::WindowFormat;
    use butterpollo_media_policy::rtsp::Negotiated;
    let negotiated = Negotiated {
        whole_frames: true,
        codec: 0,
        ..Default::default()
    };
    format
        .with_window(WindowFormat::from_negotiated(&negotiated, (0, 0), (1280, 720), 96).unwrap())
        .unwrap()
}

impl WindowSource for CountingSource {
    type Image = u64;
    type Encoded = Vec<u8>;

    fn stream_format(&self) -> Result<super::super::feed::StreamFormat> {
        Ok(counting_stream(self.window))
    }

    fn workspace_displays(&mut self) -> Result<Topology> {
        let mut state = self.state.borrow_mut();
        state.workspace_reads += 1;
        Ok(counting_topology(i32::from(state.drift)))
    }

    fn recheck(&mut self) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.checks += 1;
        state.alive.then_some(()).ok_or(ProviderError::Unavailable)
    }

    fn acquire(&mut self) -> Result<Option<(Instant, u64)>> {
        let mut state = self.state.borrow_mut();
        state.acquires += 1;
        if state.fault == WorkFault::DropOnAcquire {
            state.alive = false;
        }
        Ok(Some((Instant::now(), state.acquires as u64)))
    }

    fn encode(&mut self, _: u64, _: bool, _: u32) -> Result<Output<Vec<u8>>> {
        let mut state = self.state.borrow_mut();
        state.encodes += 1;
        if state.fault == WorkFault::DropOnEncode {
            state.alive = false;
        }
        Ok(Output::Pending)
    }

    fn poll(&mut self) -> Result<Output<Vec<u8>>> {
        let mut state = self.state.borrow_mut();
        state.polls += 1;
        if state.fault == WorkFault::DropOnPoll {
            state.alive = false;
        }
        Ok(Output::Pending)
    }
}

fn counting_worker(
    window: bool,
    fault: WorkFault,
) -> (
    Worker<Inbox, CountingSource>,
    Inbox,
    [u8; 16],
    Rc<RefCell<CountingState>>,
) {
    let port = Inbox::default();
    let binding = Binding::new(
        5,
        Selection::new(5, ApprovalScope([9; 16]))
            .unwrap()
            .for_application(42.try_into().unwrap()),
        [64; 16],
    )
    .unwrap();
    let key = binding.key();
    let state = Rc::new(RefCell::new(CountingState::new()));
    state.borrow_mut().fault = fault;
    let source = CountingSource::new(state.clone(), window);
    let worker = Worker::new(port.clone(), binding, source).unwrap();
    (worker, port, key, state)
}

fn pump_reply(
    worker: &mut Worker<Inbox, CountingSource>,
    port: &mut Inbox,
    key: [u8; 16],
    sequence: u64,
    request: Request,
) -> Reply {
    port.try_send(&encode(key, sequence, request).unwrap())
        .unwrap();
    assert!(worker.pump().unwrap());
    decode(key, sequence, &port.try_receive().unwrap().unwrap()).unwrap()
}

#[test]
fn worker_brackets_capture_encode_and_poll_once_but_check_performs_one_full_check() {
    let (mut worker, mut port, key, state) = counting_worker(false, WorkFault::None);
    assert_eq!(state.borrow().checks, 1, "new source is checked once");

    assert!(matches!(
        pump_reply(&mut worker, &mut port, key, 1, Request::Describe {}),
        Reply::Format { .. }
    ));
    assert_eq!(state.borrow().checks, 3, "Describe keeps pre/post checks");
    assert!(matches!(
        pump_reply(&mut worker, &mut port, key, 2, Request::Acquire {}),
        Reply::Captured { .. }
    ));
    assert_eq!(state.borrow().checks, 5, "Acquire keeps pre/post checks");
    assert!(matches!(
        pump_reply(
            &mut worker,
            &mut port,
            key,
            3,
            Request::Encode {
                image: 2,
                keyframe: true,
                bitrate_kbps: 6000,
            }
        ),
        Reply::Pending { image: 2 }
    ));
    assert_eq!(state.borrow().checks, 7, "Encode keeps pre/post checks");
    assert!(matches!(
        pump_reply(&mut worker, &mut port, key, 4, Request::Poll { image: 2 }),
        Reply::Pending { image: 2 }
    ));
    assert_eq!(state.borrow().checks, 9, "Poll keeps pre/post checks");
    assert!(matches!(
        pump_reply(&mut worker, &mut port, key, 5, Request::Check {}),
        Reply::Checked {}
    ));
    assert_eq!(
        state.borrow().checks,
        10,
        "Check itself performs exactly one full source check"
    );
    assert!(matches!(
        pump_reply(&mut worker, &mut port, key, 6, Request::Check {}),
        Reply::Checked {}
    ));
    assert_eq!(
        state.borrow().checks,
        11,
        "repeated Check requests remain one full source check each"
    );
    {
        let state = state.borrow();
        assert_eq!((state.acquires, state.encodes, state.polls), (1, 1, 1));
        assert_eq!(state.workspace_reads, 0);
    }

    // A source that disappears during Check fails closed without a reply and
    // does not run a second source check before retiring the worker.
    state.borrow_mut().alive = false;
    port.try_send(&encode(key, 7, Request::Check {}).unwrap())
        .unwrap();
    assert!(worker.pump().is_err());
    assert_eq!(state.borrow().checks, 12);
    assert!(port.try_receive().unwrap().is_none());
    assert!(worker.pump().is_err());
}

#[test]
fn workspace_drift_is_rejected_on_encode_poll_and_single_check_without_a_reply() {
    for case in ["encode", "poll", "check"] {
        let (mut worker, mut port, key, state) = counting_worker(true, WorkFault::None);
        assert!(matches!(
            pump_reply(&mut worker, &mut port, key, 1, Request::Describe {}),
            Reply::Format { .. }
        ));
        assert!(matches!(
            pump_reply(
                &mut worker,
                &mut port,
                key,
                2,
                Request::WorkspaceDisplays {}
            ),
            Reply::WorkspaceDisplays { .. }
        ));
        assert!(matches!(
            pump_reply(&mut worker, &mut port, key, 3, Request::Acquire {}),
            Reply::Captured { .. }
        ));
        let mut next = 4;
        if case == "poll" {
            assert!(matches!(
                pump_reply(
                    &mut worker,
                    &mut port,
                    key,
                    next,
                    Request::Encode {
                        image: 3,
                        keyframe: true,
                        bitrate_kbps: 6000,
                    }
                ),
                Reply::Pending { image: 3 }
            ));
            next += 1;
        }
        state.borrow_mut().drift = true;
        let request = match case {
            "encode" => Request::Encode {
                image: 3,
                keyframe: true,
                bitrate_kbps: 6000,
            },
            "poll" => Request::Poll { image: 3 },
            "check" => Request::Check {},
            _ => unreachable!(),
        };
        port.try_send(&encode(key, next, request).unwrap()).unwrap();
        assert!(worker.pump().is_err(), "{case} must reject display drift");
        assert!(
            port.try_receive().unwrap().is_none(),
            "{case} must not emit a stale reply after drift"
        );
        assert!(worker.pump().is_err(), "{case} retires the worker");
        if case == "poll" {
            assert_eq!(
                state.borrow().polls,
                0,
                "pre-poll check rejects drift first"
            );
        }
    }
}

#[test]
fn host_remote_checked_operations_emit_no_extra_check_rpc_and_keep_explicit_recheck() {
    use std::collections::VecDeque;

    const KEY: [u8; 16] = [0x44; 16];
    struct Script {
        state: Arc<Mutex<ScriptState>>,
    }
    #[derive(Default)]
    struct ScriptState {
        replies: VecDeque<Vec<u8>>,
        inbound: Option<Vec<u8>>,
        sent: Vec<Vec<u8>>,
    }
    impl Port for Script {
        fn try_send(&mut self, data: &[u8]) -> Result<bool> {
            let mut state = self.state.lock().unwrap();
            state.sent.push(data.to_owned());
            state.inbound = Some(
                state
                    .replies
                    .pop_front()
                    .ok_or(ProviderError::Unavailable)?,
            );
            Ok(true)
        }
        fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.state.lock().unwrap().inbound.take())
        }
    }

    let state = Arc::new(Mutex::new(ScriptState {
        replies: VecDeque::from([
            encode(KEY, 1, Reply::Captured { age_ns: 0 }).unwrap(),
            encode(KEY, 2, Reply::Pending { image: 1 }).unwrap(),
            encode(KEY, 3, Reply::Pending { image: 1 }).unwrap(),
            encode(KEY, 4, Reply::Checked {}).unwrap(),
        ]),
        inbound: None,
        sent: Vec::new(),
    }));
    let script = Script {
        state: state.clone(),
    };
    let exchange = Exchange {
        port: script,
        key: KEY,
        sequence: 0,
        pending: None,
        captured: None,
        last_picture: None,
    };
    let mut remote = Remote {
        exchange: Arc::new(Mutex::new(Some(exchange))),
        application: Some(42),
        capture_lead: Duration::ZERO,
    };
    assert!(matches!(remote.acquire_checked().unwrap(), Some((_, 1))));
    assert!(matches!(
        remote.encode_checked(1, true, 6000).unwrap(),
        Output::Pending
    ));
    assert!(matches!(remote.poll_checked().unwrap(), Output::Pending));
    remote.recheck().unwrap();

    let ops: Vec<String> = state
        .lock()
        .unwrap()
        .sent
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let _ = decode::<Request>(KEY, index as u64 + 1, bytes).unwrap();
            let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            value["body"]["op"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(ops, ["acquire", "encode", "poll", "check"]);
}

#[test]
fn worker_rejects_disappearance_during_capture_encode_or_poll_before_any_reply() {
    for (fault, acquires, encodes, polls) in [
        (WorkFault::DropOnAcquire, 1, 0, 0),
        (WorkFault::DropOnEncode, 1, 1, 0),
        (WorkFault::DropOnPoll, 1, 1, 1),
    ] {
        let (mut worker, mut port, key, state) = counting_worker(false, fault);
        assert!(matches!(
            pump_reply(&mut worker, &mut port, key, 1, Request::Describe {}),
            Reply::Format { .. }
        ));
        if matches!(fault, WorkFault::DropOnAcquire) {
            port.try_send(&encode(key, 2, Request::Acquire {}).unwrap())
                .unwrap();
            assert!(worker.pump().is_err());
        } else {
            assert!(matches!(
                pump_reply(&mut worker, &mut port, key, 2, Request::Acquire {}),
                Reply::Captured { .. }
            ));
            port.try_send(
                &encode(
                    key,
                    3,
                    Request::Encode {
                        image: 2,
                        keyframe: true,
                        bitrate_kbps: 6000,
                    },
                )
                .unwrap(),
            )
            .unwrap();
            if matches!(fault, WorkFault::DropOnEncode) {
                assert!(worker.pump().is_err());
            } else {
                assert!(worker.pump().unwrap());
                assert!(matches!(
                    decode::<Reply>(key, 3, &port.try_receive().unwrap().unwrap()),
                    Ok(Reply::Pending { image: 2 })
                ));
                port.try_send(&encode(key, 4, Request::Poll { image: 2 }).unwrap())
                    .unwrap();
                assert!(worker.pump().is_err());
            }
        }
        let state = state.borrow();
        assert_eq!(
            (state.acquires, state.encodes, state.polls),
            (acquires, encodes, polls),
            "fault {fault:?} reached the intended mutable work"
        );
        assert!(!state.alive);
        drop(state);
        assert!(
            port.try_receive().unwrap().is_none(),
            "fault must close without returning a stale reply"
        );
        assert!(worker.pump().is_err());
    }
}
