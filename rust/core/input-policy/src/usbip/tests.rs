use super::*;
use crate::steam_deck::{REPORT_PERIOD, SteamDeck};

#[test]
fn the_start_hook_runs_first_on_both_server_threads() {
    static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn record() -> Box<dyn std::any::Any> {
        let name = std::thread::current().name().unwrap_or_default().to_owned();
        STARTED.lock().unwrap().push(name);
        Box::new(())
    }
    let export = Export::listen_started(SteamDeck::new("TEST"), REPORT_PERIOD, record).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while STARTED.lock().unwrap().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "a server thread skipped the hook"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(export);
    let mut started = STARTED.lock().unwrap().clone();
    started.sort();
    assert_eq!(started, ["usbip-accept", "usbip-reports"]);
}

#[test]
fn dropping_an_idle_export_does_not_need_a_loopback_connection() {
    for idle in [Duration::ZERO, READ_SLICE * 2] {
        let mut export = Export::listen(SteamDeck::new("TEST"), REPORT_PERIOD).unwrap();
        // An unreachable advertised port makes the old self-connect wake-up
        // fail on unrestricted machines too. Shutdown must use no connection.
        export.port = 0;
        std::thread::sleep(idle);
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            drop(export);
            done.send(()).unwrap();
        });
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }
}

#[test]
fn composite_audio_round_trips_packet_descriptors_and_actuator_pcm() {
    let mut pad = crate::dualsense::DualSense::new(0, 3);
    pad.capabilities(crate::haptics::CAPABILITY);
    // A loaded machine can wake the report thread more than `MAX_AGE` late, and `listen`
    // then drops the audio as stale. This test is about the descriptors and the PCM.
    let export =
        Export::listen_with(pad, REPORT_PERIOD, Duration::from_secs(60), || Box::new(())).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    request.extend_from_slice(b"1-1");
    request.resize(40, 0);
    client.write_all(&request).unwrap();
    let mut imported = [0; 320];
    client.read_exact(&mut imported).unwrap();
    assert_eq!(be32(&imported, 8 + 296), 3, "high speed");
    assert_eq!(&imported[8 + 300..8 + 304], &[5, 0x4c, 0x0c, 0xe6]);
    // Five 1 ms packets with deliberate padding between packets. USB/IP
    // offsets describe the transfer buffer, not concatenated audio.
    let packet_size = 384;
    let stride = 392;
    let length = stride * 5;
    let mut wire = vec![];
    for n in [CMD_SUBMIT, 7, 0x0001_0002, 0, 1, 0, length, 0, 5, 1] {
        wire.extend_from_slice(&n.to_be_bytes());
    }
    wire.extend_from_slice(&[0; 8]);
    let mut audio = vec![0xcc; length as usize];
    for packet in 0..5 {
        for frame in audio[packet * stride as usize..packet * stride as usize + packet_size]
            .as_chunks_mut::<8>()
            .0
        {
            frame.copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 1, 0x80, 2, 0x7f]);
        }
    }
    wire.extend_from_slice(&audio);
    for p in 0..5 {
        for n in [p * stride, packet_size as u32, 0, 0] {
            wire.extend_from_slice(&n.to_be_bytes());
        }
    }
    // The export stamps the PCM after this; draining as of now keeps a
    // loaded test machine's delay out of the queue's 20 ms freshness limit.
    let submitted = std::time::Instant::now();
    client.write_all(&wire).unwrap();
    let mut reply = [0; 48 + 5 * 16];
    client.read_exact(&mut reply).unwrap();
    assert_eq!(be32(&reply, 0), RET_SUBMIT);
    assert_eq!(be32(&reply, 4), 7);
    assert_eq!(be32(&reply, 20), 0);
    assert_eq!(be32(&reply, 24), length);
    assert_eq!(be32(&reply, 32), 5);
    for (i, descriptor) in reply[48..].as_chunks::<16>().0.iter().enumerate() {
        assert_eq!(be32(descriptor, 0), i as u32 * stride);
        assert_eq!(be32(descriptor, 8), packet_size as u32);
        assert_eq!(be32(descriptor, 12), 0);
    }
    let frames = export.with(|pad| pad.take_pcm_at(submitted));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].samples, [1, 0x80, 2, 0x7f].repeat(240));
    // The next HID control request still parses after isochronous metadata.
    submit(
        &mut client,
        8,
        0,
        true,
        3,
        [0xa1, 1, 0x85, 3, 3, 0, 3, 0],
        &[],
    );
    assert_eq!(
        self::reply(&mut client),
        (RET_SUBMIT, 8, 0, vec![0x85, 0, 0])
    );
}

fn import(port: u16) -> TcpStream {
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut reply = [0u8; 8 + 312];
    client.read_exact(&mut reply).unwrap();
    assert_eq!(&reply[..8], &op_reply(0x0003, 0)[..]);
    // idVendor and idProduct, big-endian, after path, busid and three u32s.
    assert_eq!(&reply[8 + 300..8 + 304], &[0x28, 0xde, 0x12, 0x05]);
    assert_eq!(reply[8 + 311], 3, "three interfaces");
    client
}
fn submit(
    client: &mut TcpStream,
    seqnum: u32,
    endpoint: u32,
    inward: bool,
    length: u32,
    setup: [u8; 8],
    data: &[u8],
) {
    let mut b = vec![];
    for n in [
        CMD_SUBMIT,
        seqnum,
        0x0001_0002,
        u32::from(inward),
        endpoint,
        0,
        length,
        0,
        0,
        0,
    ] {
        b.extend_from_slice(&n.to_be_bytes());
    }
    b.extend_from_slice(&setup);
    b.extend_from_slice(data);
    client.write_all(&b).unwrap();
}
/// A reply's command, seqnum, status and data.
fn reply(client: &mut TcpStream) -> (u32, u32, i32, Vec<u8>) {
    let mut h = [0u8; 48];
    client.read_exact(&mut h).unwrap();
    let command = be32(&h, 0);
    let length = if command == RET_SUBMIT {
        be32(&h, 24) as usize
    } else {
        0
    };
    let mut data = vec![0; length];
    // Only IN replies carry data; these tests only ask for IN data.
    client.read_exact(&mut data).unwrap();
    (command, be32(&h, 4), be32(&h, 20) as i32, data)
}

#[test]
fn a_client_imports_the_deck_reads_its_descriptors_and_gets_reports() {
    let export = Export::listen(SteamDeck::new("TEST"), REPORT_PERIOD).unwrap();
    let mut client = import(export.port());
    // GET_DESCRIPTOR(device), 18 bytes.
    submit(
        &mut client,
        1,
        0,
        true,
        18,
        [0x80, 6, 0, 1, 0, 0, 18, 0],
        &[],
    );
    let (command, seqnum, status, data) = reply(&mut client);
    assert_eq!((command, seqnum, status), (RET_SUBMIT, 1, 0));
    assert_eq!(&data[8..12], &[0xde, 0x28, 0x05, 0x12]);
    // A device qualifier stalls.
    submit(
        &mut client,
        2,
        0,
        true,
        10,
        [0x80, 6, 0, 6, 0, 0, 10, 0],
        &[],
    );
    assert_eq!(reply(&mut client).2, EPIPE);
    // SET_REPORT carries data out and returns none.
    let mut ask = [0u8; 64];
    ask[0] = 0xae;
    submit(
        &mut client,
        3,
        0,
        false,
        64,
        [0x21, 9, 0, 3, 2, 0, 64, 0],
        &ask,
    );
    let mut h = [0u8; 48];
    client.read_exact(&mut h).unwrap();
    assert_eq!((be32(&h, 4), be32(&h, 20), be32(&h, 24)), (3, 0, 64));
    assert!(export.imported());
    assert!(!export.polled(), "control requests are not reading reports");
    assert_eq!(export.polled_for(), None);

    // The mouse endpoint never reports; the controller reports on its own.
    submit(&mut client, 4, 1, true, 8, [0; 8], &[]);
    submit(&mut client, 5, 3, true, 64, [0; 8], &[]);
    let (_, seqnum, status, data) = reply(&mut client);
    assert_eq!((seqnum, status, data.len()), (5, 0, 64));
    assert!(export.polled(), "an interrupt IN transfer was asked for");
    // From the first request on: later requests do not move it.
    let first = export.polled_for().unwrap();
    assert_eq!(&data[..4], &[1, 0, 9, 64]);

    // A change goes out at once.
    submit(&mut client, 6, 3, true, 64, [0; 8], &[]);
    let start = Instant::now();
    export.with(|deck| {
        deck.state.apply(&crate::input::Input::Controller {
            id: 0,
            active: 1,
            buttons: 0x1000,
            left_trigger: 0,
            right_trigger: 0,
            sticks: [0; 4],
        })
    });
    export.changed();
    let (_, seqnum, _, data) = reply(&mut client);
    assert_eq!(seqnum, 6);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(export.polled_for().unwrap() >= first);
    // A periodic report may have raced the change; the next has it.
    let pressed = |data: &[u8]| data[8] & 0x80 != 0;
    if !pressed(&data) {
        submit(&mut client, 7, 3, true, 64, [0; 8], &[]);
        assert!(pressed(&reply(&mut client).3));
    }

    // Unlinking the held mouse transfer cancels it; an unknown one is gone already.
    let mut unlink = vec![];
    for n in [CMD_UNLINK, 8, 0x0001_0002, 0, 1, 4] {
        unlink.extend_from_slice(&n.to_be_bytes());
    }
    unlink.resize(48, 0);
    client.write_all(&unlink).unwrap();
    assert_eq!(reply(&mut client), (RET_UNLINK, 8, ECONNRESET, vec![]));
    unlink[20..24].copy_from_slice(&99u32.to_be_bytes());
    client.write_all(&unlink).unwrap();
    assert_eq!(reply(&mut client).2, 0);

    // Dropping the export disconnects the client promptly, though the
    // client keeps its end open.
    let start = Instant::now();
    drop(export);
    assert!(start.elapsed() < Duration::from_secs(2));
    let mut rest = vec![];
    match client.read_to_end(&mut rest) {
        Ok(_) => assert!(rest.is_empty()),
        Err(error) => assert!(!matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        )),
    }
}

#[test]
fn the_device_can_be_listed_and_attached_again_after_a_disconnect() {
    let export = Export::listen(SteamDeck::new("TEST"), REPORT_PERIOD).unwrap();
    let mut list = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    list.write_all(&op_reply(OP_REQ_DEVLIST, 0)).unwrap();
    let mut reply = vec![];
    list.read_to_end(&mut reply).unwrap();
    assert_eq!(reply.len(), 8 + 4 + 312 + 3 * 4);
    assert_eq!(&reply[8..12], &1u32.to_be_bytes());

    let first = import(export.port());
    drop(first);
    let mut second = import(export.port());
    submit(&mut second, 1, 3, true, 64, [0; 8], &[]);
    assert_eq!(reply_len(&mut second), 64);

    // A wrong bus ID is refused.
    let mut wrong = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    request.extend_from_slice(&[b'9'; 32]);
    wrong.write_all(&request).unwrap();
}
fn reply_len(client: &mut TcpStream) -> usize {
    reply(client).3.len()
}

/// A bulk IN transfer waiting before its command is answered once the
/// command arrives, after the command's own completion, and the held
/// HID transfer starts reporting once the command starts the reports.
#[test]
fn a_held_bulk_read_gets_the_answer_to_the_command_sent_after_it() {
    use crate::switch2::{REPORT_PERIOD as PERIOD, Switch2Pro};
    let export = Export::listen(Switch2Pro::new("TEST"), PERIOD).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut answer = [0u8; 8 + 312];
    client.read_exact(&mut answer).unwrap();
    assert_eq!(&answer[8 + 300..8 + 304], &[0x05, 0x7e, 0x20, 0x69]);
    assert_eq!(answer[8 + 311], 2, "two interfaces");
    // The HID report and the bulk reply wait: nothing is started yet.
    submit(&mut client, 1, 1, true, 64, [0; 8], &[]);
    submit(&mut client, 2, 2, true, 64, [0; 8], &[]);
    // Select report 0x05, then start the reports.
    let select = [
        0x03, 0x91, 0x00, 0x0a, 0x00, 0x04, 0x00, 0x00, 0x05, 0, 0, 0,
    ];
    submit(
        &mut client,
        3,
        2,
        false,
        select.len() as u32,
        [0; 8],
        &select,
    );
    // A command's completion and the answer on a held read go out from different threads,
    // in either order (a client matches them by seqnum). An OUT completion carries no data.
    let replies = |client: &mut TcpStream, count: usize, out: &[u32]| {
        let mut seen = std::collections::BTreeMap::new();
        for _ in 0..count {
            let mut h = [0u8; 48];
            client.read_exact(&mut h).unwrap();
            assert_eq!((be32(&h, 0), be32(&h, 20)), (RET_SUBMIT, 0));
            let seqnum = be32(&h, 4);
            let length = if out.contains(&seqnum) {
                0
            } else {
                be32(&h, 24) as usize
            };
            let mut data = vec![0; length];
            client.read_exact(&mut data).unwrap();
            seen.insert(seqnum, data);
        }
        seen
    };
    let seen = replies(&mut client, 2, &[3]);
    assert_eq!(seen.keys().copied().collect::<Vec<_>>(), [2, 3]);
    assert_eq!(&seen[&2][..4], &[0x03, 0x01, 0x00, 0x0a]);
    let start = [
        0x03, 0x91, 0x00, 0x0d, 0x00, 0x08, 0x00, 0x00, 1, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ];
    submit(&mut client, 4, 2, false, start.len() as u32, [0; 8], &start);
    submit(&mut client, 5, 2, true, 64, [0; 8], &[]);
    // The reports start: the held HID read reports, beside the command's completion and
    // its answer.
    let seen = replies(&mut client, 3, &[4]);
    assert_eq!(seen.keys().copied().collect::<Vec<_>>(), [1, 4, 5]);
    assert_eq!(seen[&1][0], 0x05, "the held HID read reports");
    assert_eq!(&seen[&5][..4], &[0x03, 0x01, 0x00, 0x0d]);
}

/// A device that has a report only after a change, as a mouse or touchpad.
struct Quiet {
    report: Option<Vec<u8>>,
}
impl Device for Quiet {
    fn describe(&self) -> UsbDevice {
        UsbDevice {
            speed: 2,
            vendor: 0x1209,
            product: 1,
            release: 1,
            interfaces: vec![(3, 0, 2)],
        }
    }
    fn control(&mut self, _setup: &Setup, _data: &[u8]) -> Option<Vec<u8>> {
        Some(vec![])
    }
    fn interrupt(&mut self, _endpoint: u8) -> Option<Vec<u8>> {
        self.report.take()
    }
    fn interrupt_ready(&self, _endpoint: u8) -> bool {
        self.report.is_some()
    }
}

#[test]
fn an_event_driven_endpoint_is_naked_until_its_next_change() {
    let export = Export::listen(Quiet { report: None }, Duration::from_millis(1)).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut imported = [0u8; 8 + 312];
    client.read_exact(&mut imported).unwrap();
    assert_eq!(&imported[..8], &op_reply(0x0003, 0)[..]);

    submit(&mut client, 1, 1, true, 8, [0; 8], &[]);
    // Many periods pass without a report: the poll is NAKed, not answered empty.
    client
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut byte = [0u8; 1];
    assert!(client.peek(&mut byte).is_err());

    export.with(|quiet| quiet.report = Some(vec![1, 2, 3]));
    export.changed();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(reply(&mut client), (RET_SUBMIT, 1, 0, vec![1, 2, 3]));

    // The next poll waits again for the next change.
    submit(&mut client, 2, 1, true, 8, [0; 8], &[]);
    client
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    assert!(client.peek(&mut byte).is_err());
    export.with(|quiet| quiet.report = Some(vec![4]));
    export.changed();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(reply(&mut client), (RET_SUBMIT, 2, 0, vec![4]));
}

/// `with_changed` is `with` followed by `changed`, with the device lock taken
/// once; a change no transfer waits for is not lost either, because the
/// transfer that arrives for it wakes the report thread itself.
#[test]
fn a_change_reaches_the_report_thread_with_and_without_a_waiting_transfer() {
    let export = Export::listen(Quiet { report: None }, Duration::from_millis(1)).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut imported = [0u8; 8 + 312];
    client.read_exact(&mut imported).unwrap();
    assert_eq!(&imported[..8], &op_reply(0x0003, 0)[..]);
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // A waiting transfer is served at once.
    submit(&mut client, 1, 1, true, 8, [0; 8], &[]);
    export.with_changed(|quiet| quiet.report = Some(vec![1, 2, 3]));
    assert_eq!(reply(&mut client), (RET_SUBMIT, 1, 0, vec![1, 2, 3]));

    // No transfer waits for this change; the next transfer still gets its
    // report without waiting for a period.
    export.with_changed(|quiet| quiet.report = Some(vec![9]));
    submit(&mut client, 2, 1, true, 8, [0; 8], &[]);
    assert_eq!(reply(&mut client), (RET_SUBMIT, 2, 0, vec![9]));
}

struct Queued(VecDeque<Vec<u8>>);
impl Device for Queued {
    fn describe(&self) -> UsbDevice {
        UsbDevice {
            speed: 2,
            vendor: 0x1209,
            product: 1,
            release: 1,
            interfaces: vec![(3, 0, 2)],
        }
    }
    fn control(&mut self, _setup: &Setup, _data: &[u8]) -> Option<Vec<u8>> {
        Some(vec![])
    }
    fn interrupt(&mut self, _endpoint: u8) -> Option<Vec<u8>> {
        self.0.pop_front()
    }
    fn interrupt_ready(&self, _endpoint: u8) -> bool {
        !self.0.is_empty()
    }
    fn interrupt_queued(&self, _endpoint: u8) -> bool {
        !self.0.is_empty()
    }
}

#[test]
fn queued_reports_drain_onto_waiting_transfers_without_waiting_a_period() {
    let export = Export::listen(Queued(VecDeque::new()), Duration::from_secs(10)).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut imported = [0u8; 8 + 312];
    client.read_exact(&mut imported).unwrap();
    assert_eq!(&imported[..8], &op_reply(0x0003, 0)[..]);
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    submit(&mut client, 1, 1, true, 8, [0; 8], &[]);
    submit(&mut client, 2, 1, true, 8, [0; 8], &[]);
    submit(&mut client, 3, 1, true, 8, [0; 8], &[]);
    // Wait until the accept loop has queued all three transfers before pushing reports;
    // otherwise the report thread can serve #1 and clear `changed` before #2 arrives.
    let deadline = Instant::now() + Duration::from_secs(2);
    while export.shared.link.lock().unwrap().pending.len() < 3 {
        assert!(
            Instant::now() < deadline,
            "submitted interrupt transfers were not all queued"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    export.with_changed(|q| {
        q.0.extend([vec![1], vec![2], vec![3]]);
    });

    assert_eq!(reply(&mut client), (RET_SUBMIT, 1, 0, vec![1]));
    assert_eq!(reply(&mut client), (RET_SUBMIT, 2, 0, vec![2]));
    assert_eq!(reply(&mut client), (RET_SUBMIT, 3, 0, vec![3]));
}

struct Periodic(u8);
impl Device for Periodic {
    fn describe(&self) -> UsbDevice {
        UsbDevice {
            speed: 2,
            vendor: 0x1209,
            product: 2,
            release: 1,
            interfaces: vec![(3, 0, 0)],
        }
    }
    fn control(&mut self, _setup: &Setup, _data: &[u8]) -> Option<Vec<u8>> {
        Some(vec![])
    }
    fn interrupt(&mut self, _endpoint: u8) -> Option<Vec<u8>> {
        self.0 = self.0.wrapping_add(1);
        Some(vec![self.0])
    }
}

#[test]
fn periodic_device_with_multiple_queued_urbs_respects_period_instead_of_spinning() {
    let period = Duration::from_millis(120);
    let export = Export::listen(Periodic(0), period).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut imported = [0u8; 8 + 312];
    client.read_exact(&mut imported).unwrap();
    assert_eq!(&imported[..8], &op_reply(0x0003, 0)[..]);
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    // Queue 3 ping-pong interrupt IN URBs at once. Because `Periodic` inherits
    // `interrupt_ready() == true` and `interrupt_queued() == false`, the server must not
    // mark `link.changed = true` and spin-flood them back-to-back.
    submit(&mut client, 1, 1, true, 8, [0; 8], &[]);
    submit(&mut client, 2, 1, true, 8, [0; 8], &[]);
    submit(&mut client, 3, 1, true, 8, [0; 8], &[]);

    assert_eq!(reply(&mut client), (RET_SUBMIT, 1, 0, vec![1]));
    let after_first = Instant::now();
    assert!(
        !export.shared.link.lock().unwrap().changed,
        "periodic endpoint must clear `changed` rather than setting `more_ready`"
    );
    assert_eq!(reply(&mut client), (RET_SUBMIT, 2, 0, vec![2]));
    let gap_1_2 = after_first.elapsed();
    let after_second = Instant::now();
    assert_eq!(reply(&mut client), (RET_SUBMIT, 3, 0, vec![3]));
    let gap_2_3 = after_second.elapsed();
    assert!(
        gap_1_2 >= Duration::from_millis(80),
        "second URB drained without waiting period ({gap_1_2:?})"
    );
    assert!(
        gap_2_3 >= Duration::from_millis(80),
        "third URB drained without waiting period ({gap_2_3:?})"
    );
}

#[test]
fn switch2_bulk_queue_drains_immediately_while_hid_endpoint_stays_periodic() {
    use crate::switch2::Switch2Pro;
    let period = Duration::from_secs(10);
    let export = Export::listen(Switch2Pro::new("TEST"), period).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    let mut busid = [0u8; 32];
    busid[..3].copy_from_slice(b"1-1");
    request.extend_from_slice(&busid);
    client.write_all(&request).unwrap();
    let mut imported = [0u8; 8 + 312];
    client.read_exact(&mut imported).unwrap();
    assert_eq!(&imported[..8], &op_reply(0x0003, 0)[..]);
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    // Queue two bulk IN URBs, then send two commands whose replies queue on bulk EP 2.
    // Both bulk replies must drain immediately despite the 10 s report period.
    submit(&mut client, 1, 2, true, 64, [0; 8], &[]);
    submit(&mut client, 2, 2, true, 64, [0; 8], &[]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while export.shared.link.lock().unwrap().held.len() < 2 {
        assert!(Instant::now() < deadline, "bulk reads were not held");
        std::thread::sleep(Duration::from_millis(1));
    }
    let select = [
        0x03, 0x91, 0x00, 0x0a, 0x00, 0x04, 0x00, 0x00, 0x05, 0, 0, 0,
    ];
    export.with_changed(|pad| {
        assert!(pad.output(2, &select));
        assert!(pad.output(2, &select));
        assert!(pad.interrupt_queued(2));
        assert!(!pad.interrupt_queued(1));
    });
    let start = Instant::now();
    let (_, seq1, status1, data1) = reply(&mut client);
    let (_, seq2, status2, data2) = reply(&mut client);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "queued bulk replies waited for report period"
    );
    assert_eq!(
        (seq1, status1, &data1[..4]),
        (1, 0, &[0x03, 0x01, 0x00, 0x0a][..])
    );
    assert_eq!(
        (seq2, status2, &data2[..4]),
        (2, 0, &[0x03, 0x01, 0x00, 0x0a][..])
    );
}

#[test]
fn unlink_non_iso_or_one_iso_endpoint_preserves_other_iso_pacing() {
    use super::server::unlink_transfer;
    use super::{IsoTransfer, Link, Transfer};

    let now = Instant::now();
    let due_ep1_a = now + Duration::from_millis(10);
    let due_ep1_b = now + Duration::from_millis(20);
    let due_ep2 = now + Duration::from_millis(50);

    let iso = |seqnum, endpoint, due| IsoTransfer {
        seqnum,
        endpoint,
        input: true,
        length: 0,
        packets: Vec::new(),
        data: Vec::new(),
        due,
        start_frame: 0,
    };

    let mut link = Link::default();
    link.held.push(Transfer {
        seqnum: 5,
        endpoint: 3,
        length: 8,
    });
    link.iso.push_back(iso(10, 1, due_ep1_a));
    link.iso.push_back(iso(11, 1, due_ep1_b));
    link.iso.push_back(iso(20, 2, due_ep2));
    link.iso_next[1] = Some(due_ep1_b);
    link.iso_next[2] = Some(due_ep2);

    // Unlinking a non-ISO interrupt transfer or missing seqnum must leave ISO deadlines untouched.
    assert!(!unlink_transfer(&mut link, 999));
    assert!(unlink_transfer(&mut link, 5));
    assert_eq!(link.iso_next[1], Some(due_ep1_b));
    assert_eq!(link.iso_next[2], Some(due_ep2));

    // Unlinking one ISO transfer on endpoint 1 recomputes only endpoint 1's deadline.
    assert!(unlink_transfer(&mut link, 11));
    assert_eq!(link.iso_next[1], Some(due_ep1_a));
    assert_eq!(link.iso_next[2], Some(due_ep2));

    // Unlinking the last ISO transfer on endpoint 1 clears endpoint 1 without disturbing endpoint 2.
    assert!(unlink_transfer(&mut link, 10));
    assert_eq!(link.iso_next[1], None);
    assert_eq!(link.iso_next[2], Some(due_ep2));
}

#[test]
fn set_interface_alt_zero_drains_inflight_iso_out_and_flushes_speaker_tail() {
    let mut pad = crate::dualsense::DualSense::new(0, 3);
    pad.audio(crate::controller_audio::CONTROL, &[1, 1, 3, 0, 7, 0, 0, 0]);
    let export =
        Export::listen_with(pad, REPORT_PERIOD, Duration::from_secs(60), || Box::new(())).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = op_reply(OP_REQ_IMPORT, 0);
    request.extend_from_slice(b"1-1");
    request.resize(40, 0);
    client.write_all(&request).unwrap();
    let mut imported = [0; 320];
    client.read_exact(&mut imported).unwrap();

    // 7 ms of 48-frame speaker packets (336 frames = 1 full 240-frame block + 96-frame tail).
    let packets = 7u32;
    let packet_size = 384u32;
    let length = packet_size * packets;
    let mut wire = Vec::new();
    for n in [CMD_SUBMIT, 7, 0x0001_0002, 0, 1, 0, length, 0, packets, 1] {
        wire.extend_from_slice(&n.to_be_bytes());
    }
    wire.extend_from_slice(&[0; 8]);
    let speaker_sample = [12000i16.to_le_bytes(), (-12000i16).to_le_bytes()].concat();
    let frame_8b = [speaker_sample.as_slice(), &[0, 0, 0, 0]].concat();
    wire.extend_from_slice(&frame_8b.repeat(48 * packets as usize));
    for p in 0..packets {
        for n in [p * packet_size, packet_size, 0, 0] {
            wire.extend_from_slice(&n.to_be_bytes());
        }
    }
    let submitted = Instant::now();
    // Send ISO OUT followed immediately by SET_INTERFACE(1, alt=0) while ISO OUT is in-flight.
    client.write_all(&wire).unwrap();
    submit(&mut client, 8, 0, false, 0, [1, 11, 0, 0, 1, 0, 0, 0], &[]);

    let mut iso_reply = [0u8; 48 + 7 * 16];
    client.read_exact(&mut iso_reply).unwrap();
    assert_eq!(be32(&iso_reply, 0), RET_SUBMIT);
    assert_eq!(be32(&iso_reply, 4), 7);
    assert_eq!(
        be32(&iso_reply, 20) as i32,
        0,
        "in-flight ISO OUT must be drained cleanly instead of ECONNRESET"
    );

    let mut ctrl_reply = [0u8; 48];
    client.read_exact(&mut ctrl_reply).unwrap();
    assert_eq!(be32(&ctrl_reply, 0), RET_SUBMIT);
    assert_eq!(be32(&ctrl_reply, 4), 8);
    assert_eq!(be32(&ctrl_reply, 20) as i32, 0);

    let frames = export.with(|pad| pad.take_speaker_at(submitted));
    assert_eq!(
        frames.len(),
        2,
        "full packet and faded partial tail must both survive"
    );
    assert_eq!(frames[0].samples, speaker_sample.repeat(240));
    assert_eq!(frames[1].samples.len(), crate::haptics::FRAMES * 4);
    assert_eq!(&frames[1].samples[..48 * 4], speaker_sample.repeat(48));
    assert_eq!(&frames[1].samples[95 * 4..96 * 4], &[0; 4]);
    assert!(frames[1].samples[96 * 4..].iter().all(|&b| b == 0));
}

#[test]
fn single_in_flight_urb_drains_queued_hid_reports_without_waiting_for_period() {
    use crate::virtual_hid::{HidMouse, button};

    let export = Export::listen(HidMouse::new("MOUSE"), Duration::from_secs(10)).unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, export.port())).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let mut req = op_reply(OP_REQ_IMPORT, 0);
    req.extend_from_slice(b"1-1");
    req.resize(40, 0);
    client.write_all(&req).unwrap();
    let mut imported = [0u8; 320];
    client.read_exact(&mut imported).unwrap();

    export.with(|mouse| {
        mouse.button(button::LEFT, true);
        mouse.button(button::LEFT, false);
        mouse.button(button::RIGHT, true);
    });
    export.changed();

    let start = Instant::now();
    let mut reports = Vec::new();
    for seqnum in 1..=3u32 {
        let mut submit = Vec::new();
        for word in [CMD_SUBMIT, seqnum, 0x0001_0002, 1, 1, 0, 8, 0, 0, 1] {
            submit.extend_from_slice(&word.to_be_bytes());
        }
        submit.extend_from_slice(&[0u8; 8]);
        client.write_all(&submit).unwrap();

        let mut header = [0u8; 48];
        client.read_exact(&mut header).unwrap_or_else(|e| {
            panic!(
                "seqnum {seqnum} read failed ({e:?}), already got {}",
                reports.len()
            )
        });
        assert_eq!(be32(&header, 0), RET_SUBMIT);
        assert_eq!(be32(&header, 4), seqnum);
        assert_eq!(be32(&header, 24), 8);
        let mut data = [0u8; 8];
        client.read_exact(&mut data).unwrap();
        reports.push(data);
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "draining 3 queued reports with 1 URB in flight stalled on 10s period: {:?}",
        start.elapsed()
    );
    assert_eq!(reports[0][1], button::LEFT);
    assert_eq!(reports[1][1], 0);
    assert_eq!(reports[2][1], button::RIGHT);
}
