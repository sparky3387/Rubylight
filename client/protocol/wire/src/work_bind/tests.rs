//! Deterministic binding layout and rejection tests. The probe suite covers the real TLS exporter.

use super::*;

const TOKEN: &str = "test_attachment";
const GENERATION: u64 = 42;

fn context() -> Context {
    Context {
        token: Zeroizing::new(TOKEN.to_owned()),
        generation: GENERATION,
        sequence: 0,
        exporter: Zeroizing::new([0x42; 32]),
    }
}

fn pair() -> (Client, Server) {
    (
        Client {
            context: context(),
            instance: Arc::new(()),
            owner: Default::default(),
        },
        Server(context(), Arc::new(())),
    )
}

fn keyboard() -> Request {
    Request::Input(input::Request {
        challenge: std::array::from_fn(|i| i as u8),
        window: 13,
        incarnation: 17,
        first_picture: 19,
    })
}

fn read_only() -> Request {
    Request::Clipboard(clipboard::Request {
        challenge: [1; 16],
        directions: access(1).unwrap(),
    })
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    for byte in bytes {
        write!(s, "{byte:02x}").unwrap();
    }
    s
}

#[test]
fn fixed_input_transcript_and_separate_authenticators() {
    let (mut client, mut server) = pair();
    let (pending, req) = client.begin(keyboard()).unwrap();
    assert_eq!(req.len(), 96);
    assert_eq!(&req[..8], b"RWBN\x01\x04\x00\x00");
    assert_eq!(number(&req, 8), 42);
    assert_eq!(number(&req, 16), 1);
    // Independent HMAC-SHA256 vectors with little-endian fields.
    assert_eq!(
        hex(&req[64..]),
        "1d5b35824fb7605f59ec0b465907ede041894cb7b16aba526fb1ad40e9ac2ba3"
    );
    let (_, reply) = server
        .receive(TOKEN, GENERATION, &req)
        .unwrap()
        .input([0xa5; 16])
        .unwrap();
    assert_eq!(reply.len(), 112);
    assert_eq!(
        hex(&reply[80..]),
        "0929518fbc8d72a107d48f971f818620c1dfa9b065bb725e602da379335277f0"
    );
    assert_eq!(
        hex(&server.0.key(&req, &reply[..ANSWER])[..]),
        "efd927e7e51f49472bfa5b70d2d9ea836c6550cd50c6571bb7ffd41ee64b1fcd"
    );
    assert!(matches!(
        client.finish(pending, &reply),
        Ok(Invitation::Input(_))
    ));
}

#[test]
fn malformed_or_out_of_order_requests_do_not_advance_the_counter() {
    let (mut client, mut server) = pair();
    let (_, req) = client.begin(keyboard()).unwrap();
    let (_, next) = client.begin(read_only()).unwrap();
    for raw in [&req[..95], &[0; 97][..], &next[..]] {
        assert!(server.receive(TOKEN, GENERATION, raw).is_err());
    }
    for i in 0..REQUEST_LEN {
        let mut bad = req;
        bad[i] ^= 1;
        assert!(server.receive(TOKEN, GENERATION, &bad).is_err());
    }
    // A valid tag still requires canonical fields including the reserved bytes.
    for i in [0, 4, 5, 6, 7, 8, 16, 24, 40, 48, 56] {
        let mut bad = req;
        match i {
            5 => bad[5] = 2,
            24 => bad[24..40].fill(0),
            40 | 48 | 56 => bad[i..i + 8].fill(0),
            _ => bad[i] ^= 1,
        }
        let mac = client
            .context
            .mac(1, &bad[..BODY], &[])
            .finalize()
            .into_bytes();
        bad[BODY..].copy_from_slice(&mac);
        assert!(server.receive(TOKEN, GENERATION, &bad).is_err());
    }
    let verified = server.receive(TOKEN, GENERATION, &req).unwrap();
    assert!(matches!(verified.audio([1; 16]), Err(Error::Invalid)));
    assert!(matches!(
        server.receive(TOKEN, GENERATION, &req),
        Err(Error::Stale)
    ));
    assert!(server.receive(TOKEN, GENERATION, &next).is_ok());
}

#[test]
fn authenticated_responses_cannot_expand_clipboard_consent_or_replace_the_offer() {
    for bits in 0..=u8::MAX {
        assert_eq!(
            access(bits).is_ok(),
            matches!(bits, 1 | 2 | 3 | 5 | 7 | 10 | 11 | 15)
        );
    }
    let (mut client, mut server) = pair();
    let (_, req) = client.begin(read_only()).unwrap();
    let verified = server.receive(TOKEN, GENERATION, &req).unwrap();
    assert!(matches!(
        verified.clipboard([2; 16], access(3).unwrap()),
        Err(Error::Denied)
    ));
    for index in [5, 6, 7, 16, 24, 40, 64] {
        let (pending, req) = client.begin(read_only()).unwrap();
        let (_, mut reply) = server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .clipboard([2; 16], access(1).unwrap())
            .unwrap();
        match index {
            6 => reply[6] = 3,
            64 => reply[64..80].fill(0),
            _ => reply[index] ^= 1,
        }
        let tag = server
            .0
            .mac(2, &req, &reply[..ANSWER])
            .finalize()
            .into_bytes();
        reply[ANSWER..].copy_from_slice(&tag);
        assert!(client.finish(pending, &reply).is_err());
    }
}

#[test]
fn corrupt_replies_and_wrong_pending_requests_never_install_a_channel() {
    let (mut client, mut server) = pair();
    for i in 0..RESPONSE_LEN {
        let (pending, req) = client.begin(keyboard()).unwrap();
        let (_, mut reply) = server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .input([2; 16])
            .unwrap();
        reply[i] ^= 1;
        assert_eq!(client.finish(pending, &reply).err(), Some(Error::Stale));
    }
    let (first, req) = client.begin(keyboard()).unwrap();
    let (_, reply) = server
        .receive(TOKEN, GENERATION, &req)
        .unwrap()
        .input([2; 16])
        .unwrap();
    let (second, _) = client.begin(keyboard()).unwrap();
    assert_eq!(client.finish(second, &reply).err(), Some(Error::Stale));
    assert_eq!(
        client.finish(first, &reply[..111]).err(),
        Some(Error::Invalid)
    );
}

#[test]
fn zero_challenges_and_exhaustion_cannot_reuse_a_sequence() {
    let (mut client, mut server) = pair();
    let invalid = Request::Audio(audio::Request {
        direction: audio::Direction::Playback,
        challenge: [0; 16],
    });
    assert!(matches!(client.begin(invalid), Err(Error::Invalid)));
    assert_eq!(client.context.sequence, 0);
    client.context.sequence = u64::MAX - 1;
    server.0.sequence = u64::MAX - 1;
    let (_, req) = client.begin(keyboard()).unwrap();
    assert!(matches!(
        server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .input([0; 16]),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        server.receive(TOKEN, GENERATION, &req),
        Err(Error::Stale)
    ));
    assert!(matches!(client.begin(keyboard()), Err(Error::Stale)));
}

fn window(viewer: bool) -> video::Request {
    video::Request {
        challenge: std::array::from_fn(|i| i as u8),
        selection: 13,
        presentation: 17,
        revision: 19,
        viewer,
    }
}

fn display() -> Topology {
    let layout = rubylight_native_api::workspace::Layout::single_display(1920, 1080);
    Topology::new(&layout.displays).unwrap()
}

const TRACK: video::Track = video::Track {
    window: 41,
    incarnation: 29,
    base: 25,
    x: 5,
    y: 7,
    width: 1280,
    height: 720,
    scale_pct: 100,
    video_width: 1920,
    video_height: 1080,
    format: 0x100,
    colorspace: 1,
    hdr: false,
    packing: 0,
    full_range: false,
};
const APP: video::Application = video::Application {
    id: 101,
    reopen: Some(201),
};

#[test]
fn paired_video_fixed_vectors_cover_the_reply_and_the_final_per_window_key() {
    // Independent Python struct.pack / hmac.digest vectors for both RWVS
    // versions. The actual traffic key is never part of a reply.
    for (workspace, len, tag, key) in [
        (
            false,
            171,
            "df8053ed09c4a90ef6fb1f268a796fc08c9f474588234a618fd5b07b80793d1e",
            "15227d17af635cfd562f3aa5111d9f44",
        ),
        (
            true,
            212,
            "e91b025f7d2c48e43de20c547b9452b0f7d6debfc58b0ff2aa33853911ed988e",
            "b5e0952eb259210ee2db65b8b7892f6a",
        ),
    ] {
        let (mut client, mut server) = pair();
        let request = window(!workspace);
        let (pending, req) = client.begin(Request::Video { request, workspace }).unwrap();
        let verified = server.receive(TOKEN, GENERATION, &req).unwrap();
        let topology = workspace.then(display);
        let (sender, reply) = verified
            .video(
                [0xa5; 16],
                &[TRACK],
                if workspace { &[APP] } else { &[] },
                topology.as_ref(),
            )
            .unwrap();
        assert_eq!(reply.len(), len);
        assert_eq!(hex(&reply[len - 32..]), tag);
        assert_eq!(hex(&sender[0].key[..]), key);
        assert!(!hex(&reply).contains(key));
        let Invitation::Video(invite) = client.finish(pending, &reply).unwrap() else {
            panic!("unexpected type")
        };
        let received = if workspace {
            let (mut slots, monitors) = invite
                .accept_with_topology(TOKEN, GENERATION, request)
                .unwrap();
            assert!(monitors == display());
            let (stream, app) = slots.pop().unwrap();
            assert!(app == APP);
            stream
        } else {
            invite
                .accept(TOKEN, GENERATION, request)
                .unwrap()
                .pop()
                .unwrap()
        };
        assert!(received.track == TRACK);
        assert_eq!(hex(&received.key[..]), key);
    }
}

#[test]
fn paired_video_rejects_mismatched_metadata_truncation_and_modified_tags() {
    assert_eq!(MAX_RESPONSE_LEN, 2866);
    let kind = Request::Video {
        request: window(false),
        workspace: true,
    };
    let (mut client, mut server) = pair();
    assert!(matches!(
        client.begin(Request::Video {
            request: window(true),
            workspace: true
        }),
        Err(Error::Denied)
    ));
    let (_, req) = client.begin(kind).unwrap();
    assert!(matches!(
        server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .video([1; 16], &[TRACK], &[], None),
        Err(Error::Denied)
    ));
    let (_, req) = client
        .begin(Request::Video {
            request: window(true),
            workspace: false,
        })
        .unwrap();
    assert!(matches!(
        server.receive(TOKEN, GENERATION, &req).unwrap().video(
            [1; 16],
            &[TRACK],
            &[APP],
            Some(&display())
        ),
        Err(Error::Denied)
    ));
    for index in [
        5, 6, 16, 24, 40, 48, 56, 64, 80, 81, 138, 139, 155, 179, 211,
    ] {
        let (pending, req) = client.begin(kind).unwrap();
        let (_, mut reply) = server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .video([1; 16], &[TRACK], &[APP], Some(&display()))
            .unwrap();
        reply[index] ^= 1;
        assert_eq!(client.finish(pending, &reply).err(), Some(Error::Stale));
    }
    for n in [0, 1, RESPONSE_LEN, MAX_RESPONSE_LEN + 1] {
        let (pending, _) = client.begin(kind).unwrap();
        assert_eq!(
            client.finish(pending, &vec![0; n]).err(),
            Some(Error::Invalid)
        );
    }
}

fn file_request(direction: files::Direction, offset: u64) -> files::Request {
    files::Request {
        challenge: std::array::from_fn(|i| i as u8),
        offset,
        file: files::File {
            direction,
            share: 51,
            source: 52,
            version: 53,
            destination: 54,
            size: 102400,
            sha256: [0xa3; 32],
        },
    }
}

#[test]
fn file_binding_vectors_and_separate_traffic_keys() {
    // Calculated independently with struct.pack("<6Q", ...) and hmac.digest.
    for (resume, direction, offset, commitment, auth, reply_auth) in [
        (
            false,
            files::Direction::Download,
            0,
            "b8fbbfe9bc066abf49d4cecd20a075cc",
            "42864e434ec4d2a4fe967123e1a51139524ff83c91d8e8e7f52d021dfa88c505",
            "db1cf0b7536a239afa454827f578b1e69911ded4d115d6ff5dfca062bb83b900",
        ),
        (
            true,
            files::Direction::Upload,
            65536,
            "99aa15e3e5faef9a4b281b405f1475f6",
            "ced730b6db7f0f9dda78b337e94f39e30b70303e106b91df232abb75dcf3ee12",
            "db3d58f2b81bbbc666b3db14df1263dc82d5cfb447938d8cb5e58766b25a65ad",
        ),
    ] {
        let (mut client, mut server) = pair();
        let selection = file_request(direction, offset);
        let (pending, req) = client.begin_file(selection, resume).unwrap();
        assert_eq!(hex(&req[48..64]), commitment);
        assert_eq!(hex(&req[64..]), auth);
        let (actual, mut sender, reply) = server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .file([0xb4; 16], selection.file, resume)
            .unwrap();
        assert!(actual == selection);
        assert_eq!(hex(&reply[80..]), reply_auth);
        for bytes in [&req[..], &reply[..]] {
            assert!(!bytes.windows(32).any(|s| s == selection.file.sha256));
        }
        let Invitation::File(invite) = client.finish(pending, &reply).unwrap() else {
            panic!()
        };
        let mut receiver = invite.accept(TOKEN, GENERATION, selection).unwrap();
        let (a, b) = if direction == files::Direction::Download {
            (&mut sender, &mut receiver)
        } else {
            (&mut receiver, &mut sender)
        };
        let data = files::Record::data(offset, b"payload").unwrap();
        let record = a.seal(&data).unwrap();
        assert!(
            matches!(b.open(&record), Ok(files::Record::Data { offset: at, bytes }) if at == offset && bytes.as_slice() == b"payload")
        );
        let ack = b.seal(&files::Record::Ack { offset: offset + 7 }).unwrap();
        assert!(matches!(a.open(&ack), Ok(files::Record::Ack {offset: at}) if at == offset+7));
    }
}

#[test]
fn file_binding_refuses_changed_local_selection_and_consumes_the_request() {
    let (mut client, mut server) = pair();
    let req = file_request(files::Direction::Download, 0);
    for field in 0..8 {
        let mut other = req.file;
        match field {
            0 => other.share += 1,
            1 => other.source += 1,
            2 => other.version += 1,
            3 => other.destination += 1,
            4 => other.size += 1,
            5 => other.sha256[31] ^= 1,
            6 => other.direction = files::Direction::Upload,
            7 => (), // A resume at zero is distinct from a start.
            _ => unreachable!(),
        }
        let (_, wire) = client.begin_file(req, false).unwrap();
        let verified = server.receive(TOKEN, GENERATION, &wire).unwrap();
        assert!(matches!(
            client.begin(verified.request()),
            Err(Error::Denied)
        ));
        assert!(matches!(
            verified.file([1; 16], other, field == 7),
            Err(Error::Denied | Error::Stale)
        ));
        assert!(matches!(
            server.receive(TOKEN, GENERATION, &wire),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn file_binding_checks_offsets_before_allocating_a_sequence_and_keeps_replies_distinct() {
    let (mut client, mut server) = pair();
    let req = file_request(files::Direction::Upload, 0);
    for (offset, resume) in [(1, false), (req.file.size + 1, true), (u64::MAX, true)] {
        assert!(matches!(
            client.begin_file(files::Request { offset, ..req }, resume),
            Err(Error::Invalid)
        ));
    }
    assert_eq!(client.context.sequence, 0);
    let (first, raw) = client.begin_file(req, false).unwrap();
    let (_, _, answer) = server
        .receive(TOKEN, GENERATION, &raw)
        .unwrap()
        .file([1; 16], req.file, false)
        .unwrap();
    let (next, retry) = client.begin_file(req, true).unwrap();
    assert_ne!(&raw[48..64], &retry[48..64]);
    let (_, _, resumed) = server
        .receive(TOKEN, GENERATION, &retry)
        .unwrap()
        .file([2; 16], req.file, true)
        .unwrap();
    assert!(matches!(client.finish(first, &resumed), Err(Error::Stale)));
    assert!(matches!(client.finish(next, &answer), Err(Error::Stale)));
    let (mut next_client, _) = pair();
    next_client.context.exporter[0] ^= 1;
    let (_, fresh) = next_client.begin_file(req, false).unwrap();
    assert_ne!(&raw[48..64], &fresh[48..64]);
}

#[test]
fn file_binding_rejects_noncanonical_fields_even_with_an_authenticated_envelope() {
    let (mut client, mut server) = pair();
    let request = file_request(files::Direction::Download, 0);
    let (_, start) = client.begin_file(request, false).unwrap();
    let sign = |wire: &mut [u8; REQUEST_LEN]| {
        let tag = client
            .context
            .mac(1, &wire[..BODY], &[])
            .finalize()
            .into_bytes();
        wire[BODY..].copy_from_slice(&tag);
    };
    for (kind, direction, offset) in [
        (7, 0, 0),
        (7, 3, 0),
        (7, 1, 1),
        (8, 1, files::MAX_SIZE + 1),
        (8, 2, u64::MAX),
    ] {
        let mut bad = start;
        bad[5] = kind;
        bad[6] = direction;
        bad[40..48].copy_from_slice(&offset.to_le_bytes());
        sign(&mut bad);
        assert!(matches!(
            server.receive(TOKEN, GENERATION, &bad),
            Err(Error::Invalid)
        ));
    }
    // A valid request envelope with an incorrect selection consumes the
    // sequence but cannot create a channel for the approved file.
    let mut wrong = start;
    wrong[63] ^= 1;
    sign(&mut wrong);
    let checked = server.receive(TOKEN, GENERATION, &wrong).unwrap();
    assert!(matches!(
        checked.file([3; 16], request.file, false),
        Err(Error::Stale)
    ));
    assert!(matches!(
        server.receive(TOKEN, GENERATION, &start),
        Err(Error::Stale)
    ));
}

#[test]
fn refusal_is_canonical_authenticated_and_bound_to_the_exact_pending_request() {
    for kind in [
        read_only(),
        keyboard(),
        Request::Video {
            request: window(false),
            workspace: true,
        },
    ] {
        let (mut client, mut server) = pair();
        let (pending, req) = client.begin(kind).unwrap();
        server.receive(TOKEN, GENERATION, &req).unwrap();
        let refusal = server.0.refusal(&req);
        assert_eq!(refusal[7], REFUSED);
        assert_eq!(&refusal[BODY..ANSWER], &[0; 16]);
        assert!(matches!(
            client.finish(pending, &refusal),
            Err(Error::Denied)
        ));
        let (pending, req) = client.begin(kind).unwrap();
        assert!(matches!(
            client.finish(pending, &refusal),
            Err(Error::Stale)
        ));
        server.receive(TOKEN, GENERATION, &req).unwrap();
        for change in [6, BODY, ANSWER] {
            let (pending, req) = client.begin(kind).unwrap();
            server.receive(TOKEN, GENERATION, &req).unwrap();
            let mut altered = server.0.refusal(&req);
            altered[change] ^= 1;
            if change < ANSWER {
                let (body, tag) = altered.split_at_mut(ANSWER);
                tag.copy_from_slice(&server.0.mac(2, &req, body).finalize().into_bytes());
            }
            assert!(matches!(
                client.finish(pending, &altered),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn a_clipboard_binding_and_its_stop_preserve_the_negotiated_mode() {
    use framing::Peer;
    let Request::Clipboard(request) = read_only() else {
        unreachable!()
    };
    for (offer, kind, other) in [
        (read_only(), 3, 9),
        (Request::InterleavedClipboard(request), 9, 3),
    ] {
        let (mut client, mut server) = pair();
        let (pending, req) = client.begin(offer).unwrap();
        assert_eq!(req[5], kind);
        let (_, mut reply) = server
            .receive(TOKEN, GENERATION, &req)
            .unwrap()
            .clipboard([2; 16], access(1).unwrap())
            .unwrap();
        assert_eq!(reply[5], kind);
        let id = client.connection_id();
        let route = Route::from_reply(id.clone(), &reply).unwrap();
        assert_eq!(route.interleaved(), kind == 9);
        let stop = route.encode(&server.0, Peer::Host).unwrap();
        assert_eq!(stop[5], kind);
        assert!(Route::decode(&client.context, id.clone(), Peer::Host, &stop).unwrap() == route);

        // Even a validly signed answer for the other mode cannot change this offer.
        reply[5] = other;
        let (body, tag) = reply.split_at_mut(ANSWER);
        tag.copy_from_slice(&server.0.mac(2, &req, body).finalize().into_bytes());
        assert!(Route::from_reply(id, &reply).unwrap() != route);
        assert!(client.finish(pending, &reply).is_err());
    }
}

#[test]
fn interleaved_route_rejects_a_whole_item_on_header_alone() {
    let (mut client, mut server) = pair();
    let Request::Clipboard(request) = read_only() else {
        unreachable!()
    };
    let (_, req) = client
        .begin(Request::InterleavedClipboard(request))
        .unwrap();
    let (_, reply) = server
        .receive(TOKEN, GENERATION, &req)
        .unwrap()
        .clipboard([2; 16], access(1).unwrap())
        .unwrap();
    let route = Route::from_reply(client.connection_id(), &reply).unwrap();
    let total = clipboard::MAX_RECORD_BYTES as u32;
    let mut header = Vec::from(total.to_le_bytes());
    header.extend_from_slice(b"RWCB\x01\x01\x00\x00");
    header.extend_from_slice(&GENERATION.to_le_bytes());
    header.extend_from_slice(&[2; 16]);
    header.extend_from_slice(&1u64.to_le_bytes());
    header.extend_from_slice(&(total - 60).to_le_bytes());
    let decode = |bytes: &mut &[u8]| {
        framing::Decoder::default().poll_for(bytes, framing::Peer::Host, GENERATION, Some(&route))
    };
    let mut reader = header.as_slice();
    assert_eq!(decode(&mut reader), Err(framing::FrameError::Invalid));
    assert!(reader.is_empty());
    // An earlier whole-item route may still have data in transit.
    header[20] ^= 1;
    assert_eq!(
        decode(&mut header.as_slice()),
        Err(framing::FrameError::Closed)
    );
}

#[test]
fn webauthn_binding_round_trips_and_derives_working_rwwa_channels() {
    let (mut client, mut server) = pair();
    let request = webauthn::Request {
        challenge: [0x6a; 16],
    };
    let (pending, req) = client.begin(Request::WebAuthn(request)).unwrap();
    assert_eq!(&req[..8], b"RWBN\x01\x0a\x00\x00");
    assert_eq!(&req[40..64], &[0u8; 24]);

    let (mut host_ch, reply) = server
        .receive(TOKEN, GENERATION, &req)
        .unwrap()
        .webauthn([0x9c; 16])
        .unwrap();
    assert_eq!(reply.len(), RESPONSE_LEN);
    let route = Route::from_reply(client.connection_id(), &reply).unwrap();
    assert_eq!(route.service(), Service::WebAuthn);

    let Invitation::WebAuthn(invite) = client.finish(pending, &reply).unwrap() else {
        panic!("expected WebAuthn invitation");
    };
    let mut client_ch = invite.accept(TOKEN, GENERATION, request).unwrap();

    let ceremony = [0x7e; 16];
    let wire_req = host_ch
        .seal(&webauthn::Record::request(ceremony, "github.com", 30_000, &[0xa1, 0x01]).unwrap())
        .unwrap();
    let opened = client_ch.open(&wire_req).unwrap();
    assert!(matches!(
        opened,
        webauthn::Record::Request {
            ceremony_id,
            ref rp_id,
            timeout_ms: 30_000,
            ..
        } if ceremony_id == ceremony && rp_id == "github.com"
    ));

    let wire_resp = client_ch
        .seal(&webauthn::Record::response(ceremony, 0, &[0xa2, 0x02]).unwrap())
        .unwrap();
    assert!(matches!(
        host_ch.open(&wire_resp).unwrap(),
        webauthn::Record::Response {
            ceremony_id,
            status: 0,
            ..
        } if ceremony_id == ceremony
    ));

    let stop = route.encode(&server.0, framing::Peer::Host).unwrap();
    assert_eq!(stop[5], WEBAUTHN_KIND);
    assert!(
        Route::decode(
            &client.context,
            client.connection_id(),
            framing::Peer::Host,
            &stop
        )
        .unwrap()
            == route
    );
}

#[test]
fn direct_file_kind_11_binds_policy_revision_and_never_accepts_clipboard_kind_7() {
    let (mut client, mut server) = pair();
    for direction in [files::Direction::Download, files::Direction::Upload] {
        let selection = file_request(direction, 0);
        let policy_revision = 7u64;
        let (pending, req) = client
            .begin_direct_file(selection, policy_revision)
            .unwrap();
        assert_eq!(req[5], DIRECT_FILE_KIND);
        assert_eq!(req[6], direction as u8);
        assert_eq!(number(&req, 40), 0);
        // Raw digest never appears on the wire.
        assert!(!req.windows(32).any(|s| s == selection.file.sha256));

        let verified = server.receive(TOKEN, GENERATION, &req).unwrap();
        assert!(matches!(
            verified.request(),
            Request::DirectFile(claim) if claim.direction() == direction && claim.offset() == 0
        ));
        assert!(matches!(
            client.begin(verified.request()),
            Err(Error::Denied)
        ));
        let (actual, mut host_ch, reply) = verified
            .direct_file([0xc5; 16], selection.file, policy_revision)
            .unwrap();
        assert!(actual == selection);
        assert_eq!(reply[5], DIRECT_FILE_KIND);
        assert_eq!(reply[7], 1);
        assert!(!reply.windows(32).any(|s| s == selection.file.sha256));

        let Invitation::File(invite) = client.finish(pending, &reply).unwrap() else {
            panic!("expected File invitation");
        };
        let mut client_ch = invite.accept(TOKEN, GENERATION, selection).unwrap();
        let (a, b) = if direction == files::Direction::Download {
            (&mut host_ch, &mut client_ch)
        } else {
            (&mut client_ch, &mut host_ch)
        };
        let data = files::Record::data(0, b"direct-share").unwrap();
        let sealed = a.seal(&data).unwrap();
        assert!(
            matches!(b.open(&sealed), Ok(files::Record::Data { offset: 0, bytes }) if bytes.as_slice() == b"direct-share")
        );
    }

    // Cross-kind isolation: kind 7 (clipboard offer) cannot pass direct_file,
    // and kind 11 (direct file) cannot pass clipboard file().
    let selection = file_request(files::Direction::Download, 0);
    let (_, clip_req) = client.begin_file(selection, false).unwrap();
    assert_eq!(clip_req[5], 7);
    let verified_clip = server.receive(TOKEN, GENERATION, &clip_req).unwrap();
    assert!(matches!(
        verified_clip.direct_file([1; 16], selection.file, 1),
        Err(Error::Invalid)
    ));

    let (_, direct_req) = client.begin_direct_file(selection, 3).unwrap();
    assert_eq!(direct_req[5], DIRECT_FILE_KIND);
    let verified_direct = server.receive(TOKEN, GENERATION, &direct_req).unwrap();
    assert!(matches!(
        verified_direct.file([2; 16], selection.file, false),
        Err(Error::Invalid)
    ));

    // Mismatched policy_revision, share, or digest fails selection commitment and consumes sequence.
    let (_, rev_req) = client.begin_direct_file(selection, 3).unwrap();
    let verified_rev = server.receive(TOKEN, GENERATION, &rev_req).unwrap();
    assert!(matches!(
        verified_rev.direct_file([3; 16], selection.file, 4),
        Err(Error::Stale)
    ));
    assert!(matches!(
        server.receive(TOKEN, GENERATION, &rev_req),
        Err(Error::Stale)
    ));

    // Zero policy_revision and nonzero offset are rejected before allocating a sequence.
    let seq_before = client.context.sequence;
    assert!(matches!(
        client.begin_direct_file(selection, 0),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        client.begin_direct_file(
            files::Request {
                offset: 64,
                ..selection
            },
            3
        ),
        Err(Error::Invalid)
    ));
    assert_eq!(client.context.sequence, seq_before);

    // Nonzero offset in kind 11 is rejected at decode even with a valid outer MAC.
    let (_, mut bad_offset) = client.begin_direct_file(selection, 3).unwrap();
    bad_offset[40..48].copy_from_slice(&1u64.to_le_bytes());
    let tag = client
        .context
        .mac(1, &bad_offset[..BODY], &[])
        .finalize()
        .into_bytes();
    bad_offset[BODY..].copy_from_slice(&tag);
    assert!(matches!(
        server.receive(TOKEN, GENERATION, &bad_offset),
        Err(Error::Invalid)
    ));
}
