//! Separate synthetic worker processes, private host subscriptions, loopback
//! video packets and Nightjar presentation. No hand-picked media keys, local
//! snapshot fabrication, operating system windows or input devices.

#[path = "video/audience.rs"]
mod audience;
#[path = "video/channels.rs"]
mod channels;
#[path = "video/handoff.rs"]
mod handoff;

use super::super::super::{Loopback, SCOPE};
use super::super::{
    TestHost,
    binding::{Connection, Paired, TcpPair},
};
use super::{AttachRequest, DeviceSession, FRAME_LEN, RunDue, connected, host, input};
use host::presentation::{
    bridge::AccessUnit,
    feed::{
        Feed, WindowSource,
        input::Outcome,
        video::{self, Sender},
    },
};
use nightjar_core::{
    work_input,
    work_video::{Error, Pending, Picture, Video},
};
use nightjar_policy::workstation::{
    AttachmentResponse, AttachmentResult, FrameStamp, Role, Scope, WorkOffer,
    windows::{SurfaceKey, WindowController},
};

fn attach(member: &host::Attachment) -> (WindowController, FrameStamp) {
    let mut client = WindowController::new();
    client.negotiate(WorkOffer::Compatible);
    let role = if member.role == host::Role::Viewer {
        Role::Viewer
    } else {
        Role::Control
    };
    let request = client
        .begin_attach(Scope { role, ..SCOPE })
        .unwrap()
        .request;
    let stamp = FrameStamp {
        generation: member.generation,
        selection_revision: request.selection_revision,
        presentation: request.scope.presentation,
    };
    client
        .receive_attachment(AttachmentResponse {
            request: request.request,
            selection_revision: request.selection_revision,
            result: AttachmentResult::Affirmative {
                generation: member.generation,
                isolation_verified: true,
                scope: request.scope,
            },
        })
        .unwrap();
    (client, stamp)
}

fn subscribe<S: WindowSource<Encoded = AccessUnit>>(
    host: &mut TestHost,
    member: &host::Attachment,
    feeds: &mut [&mut Feed<S>],
    client: &mut WindowController,
    stamp: FrameStamp,
    revision: u64,
) -> (Vec<Sender>, Video) {
    let pending = Pending::new(client, stamp, revision).unwrap();
    let (senders, invite) = video::subscribe(host, member, pending.request(), feeds).unwrap();
    let (video, _) = pending
        .accept(client, &member.workspace_token(), invite)
        .unwrap();
    (senders, video)
}

fn subscribe_paired<S: WindowSource<Encoded = AccessUnit>>(
    tls: &mut impl Paired,
    host: &mut TestHost,
    member: &host::Attachment,
    feeds: &mut [&mut Feed<S>],
    client: &mut WindowController,
    pending: Pending,
    workspace: bool,
) -> (Vec<Sender>, Video) {
    let (negotiation, request) = pending.negotiate(client, tls.client(), workspace).unwrap();
    let (senders, received) = tls
        .exchange(&request, |server, record, send| {
            video::subscribe_tls(host, member, server, record, feeds, send)
        })
        .unwrap();
    let (video, _) = negotiation.accept(client, tls.client(), &received).unwrap();
    (senders, video)
}

fn advance(host: &mut TestHost, feed: &mut Feed<impl WindowSource>) {
    feed.request_keyframe();
    assert!(!feed.run_due(host).unwrap());
    assert!(feed.run_due(host).unwrap());
}

fn send(
    host: &mut TestHost,
    member: &host::Attachment,
    feed: &mut Feed<impl WindowSource<Encoded = AccessUnit>>,
    sender: &mut Sender,
    ts: u32,
) -> Vec<Vec<u8>> {
    let key = sender.window_key();
    let mut result = Vec::new();
    assert!(
        feed.deliver_video(host, sender, ts, |target, window, packets| {
            assert_eq!(window, key);
            assert!(target == member);
            result = packets.to_vec();
            true
        })
        .unwrap()
    );
    assert!(!result.is_empty());
    result
}

fn receive(
    wire: &Loopback,
    video: &mut Video,
    client: &WindowController,
    key: SurfaceKey,
    packets: &[Vec<u8>],
    now: u64,
) -> Picture {
    let mut picture = None;
    let mut datagram = [0; 2048];
    for packet in packets {
        let n = wire.datagram(packet, &mut datagram);
        let result = video.receive(client, key, &datagram[..n], now).unwrap();
        if let Some(frame) = result.picture {
            assert!(picture.replace(frame).is_none());
        }
    }
    let picture = picture.expect("one complete picture");
    assert_eq!(picture.surface(), key);
    picture
}

#[test]
fn tls_two_windows_separate_decryptors_and_only_rendered_pixels_authorize_input() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut a, _) = input::open(&calls, &mut host, &owner, 127);
    let (mut b, _) = input::open(&calls, &mut host, &owner, 118);
    let (mut client, stamp) = attach(&owner);
    let mut tls = Connection::new(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut a, &mut b],
        &mut client,
        pending,
        false,
    );
    let windows = &client.snapshot().unwrap().surfaces;
    assert_eq!(windows.len(), 2);
    assert_eq!((windows[0].scale_pct, windows[1].bounds.x), (200, -1280));
    let (first, second) = (windows[0].key, windows[1].key);
    // The host's enumeration order cannot choose a target for input.
    assert_eq!(client.focused(), None);
    assert!(work_input::Pending::new(&mut client, first).is_err());
    client.focus_surface(first).unwrap();
    assert_eq!(client.focused(), Some(first));
    advance(&mut host, &mut a);
    advance(&mut host, &mut b);
    assert!(
        a.deliver_video(&mut host, &mut senders[1], 1500, |_, _, _| panic!())
            .is_err()
    );
    let left = send(&mut host, &owner, &mut a, &mut senders[0], 1500);
    let right = send(&mut host, &owner, &mut b, &mut senders[1], 1500);
    assert!(matches!(
        video.receive(&client, second, &left[0], 1),
        Err(Error::Invalid)
    ));
    let mut damaged = right[0].clone();
    damaged[100] ^= 128;
    assert!(matches!(
        video.receive(&client, second, &damaged, 1),
        Err(Error::Invalid)
    ));
    let wire = Loopback::new();
    let p = receive(&wire, &mut video, &client, first, &left, 2);
    let q = receive(&wire, &mut video, &client, second, &right, 2);
    assert_eq!(p.revision(), 1);
    assert!(work_input::Pending::new(&mut client, first).is_err());
    video
        .present(&mut client, q, |track, frame| {
            track.x == -1280 && frame.data()[512] == 118
        })
        .unwrap();
    assert!(client.queue_key(4, true).is_err());
    assert_eq!(
        video.present(&mut client, p, |_, _| false),
        Err(Error::Unavailable)
    );
    assert!(work_input::Pending::new(&mut client, first).is_err());
    advance(&mut host, &mut a);
    let packets = send(&mut host, &owner, &mut a, &mut senders[0], 3000);
    let p = receive(&wire, &mut video, &client, first, &packets, 16_667);
    assert_eq!(p.revision(), 2);
    video
        .present(&mut client, p, |t, f| {
            t.window == first.window.raw() && f.data()[512] == 127
        })
        .unwrap();
    let (_, wrong) = work_input::Pending::new(&mut client, first)
        .unwrap()
        .negotiate(&client, &mut tls.client)
        .unwrap();
    assert!(
        tls.request(&wrong, |s, r, send| senders[1]
            .bind_input_tls(&mut host, &mut b, s, r, send))
            .is_err()
    );
    let (pending, req) = work_input::Pending::new(&mut client, first)
        .unwrap()
        .negotiate(&client, &mut tls.client)
        .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            senders[0].bind_input_tls(&mut host, &mut a, s, r, send)
        })
        .unwrap();
    let mut control = pending.accept(&client, &mut tls.client, &reply).unwrap();
    let key = client.queue_key(4, true).unwrap();
    let record = control.dispatch(&mut client, key).unwrap();
    assert_eq!(
        senders[0].dispatch_input(&mut host, &mut a, link, &tls.send_to_server(&record)),
        Ok(Outcome::Delivered)
    );
    advance(&mut host, &mut a);
    let packets = send(&mut host, &owner, &mut a, &mut senders[0], 4500);
    let p = receive(&wire, &mut video, &client, first, &packets, 33_334);
    video
        .present(&mut client, p, |_, frame| {
            frame.data()[FRAME_LEN - 5..FRAME_LEN] == [1, 0, 1, 0, 0]
        })
        .unwrap();
    let release = control.release(&mut client).unwrap();
    assert_eq!(
        senders[0].dispatch_input(&mut host, &mut a, link, &tls.send_to_server(&release)),
        Ok(Outcome::Released)
    );
}

#[test]
fn layout_replacement_expires_old_keys_queued_frames_and_remaps_capture_numbers() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, _) = input::open(&calls, &mut host, &owner, 119);
    let (mut client, stamp) = attach(&owner);
    let (mut senders, mut video) =
        subscribe(&mut host, &owner, &mut [&mut feed], &mut client, stamp, 1);
    advance(&mut host, &mut feed);
    let key = client.focused().unwrap();
    let packets = send(&mut host, &owner, &mut feed, &mut senders[0], 1500);
    let wire = Loopback::new();
    let old = receive(&wire, &mut video, &client, key, &packets, 1);
    let (mut replacement, mut next) =
        subscribe(&mut host, &owner, &mut [&mut feed], &mut client, stamp, 2);
    let fresh = client.focused().unwrap();
    assert_ne!(fresh, key);
    assert_eq!(
        video.present(&mut client, old, |_, _| panic!()),
        Err(Error::Stale)
    );
    assert!(matches!(
        next.receive(&client, fresh, &packets[0], 2),
        Err(Error::Invalid)
    ));
    advance(&mut host, &mut feed);
    assert!(
        feed.deliver_video(&mut host, &mut senders[0], 3000, |_, _, _| panic!())
            .is_err()
    );
    let packets = send(&mut host, &owner, &mut feed, &mut replacement[0], 3000);
    let p = receive(&wire, &mut next, &client, fresh, &packets, 3);
    assert_eq!(p.revision(), 2);
    next.present(&mut client, p, |_, f| f.number == 1 && f.data()[512] == 119)
        .unwrap();
    advance(&mut host, &mut feed);
    assert!(
        !feed
            .deliver_video(&mut host, &mut replacement[0], 4500, |_, _, _| false)
            .unwrap()
    );
    let pending = work_input::Pending::new(&mut client, fresh).unwrap();
    assert!(
        replacement[0]
            .bind_input(&mut host, &mut feed, pending.request())
            .is_err()
    );
    advance(&mut host, &mut feed);
    let packets = send(&mut host, &owner, &mut feed, &mut replacement[0], 6000);
    let p = receive(&wire, &mut next, &client, fresh, &packets, 4);
    assert_eq!(p.revision(), 4);
    client.connection_lost();
    assert!(matches!(
        next.receive(&client, fresh, &packets[0], 5),
        Err(Error::Stale)
    ));
    assert_eq!(
        next.present(&mut client, p, |_, _| panic!()),
        Err(Error::Stale)
    );
}

#[test]
fn viewer_key_and_revocation_are_separate_from_controller_and_resume() {
    let (calls, mut host, device, live) = connected();
    let owner = live.attachment;
    let presentation = owner.presentation;
    let (mut feed, _) = input::open(&calls, &mut host, &owner, 127);
    let (mut missing, _) = input::open(&calls, &mut host, &owner, 42);
    let (mut client, stamp) = attach(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    assert!(matches!(
        video::subscribe(&mut host, &owner, pending.request(), &mut [&mut missing]),
        Err(Error::Unavailable)
    ));
    // Even an otherwise valid approved window has no saved document
    // association unless the host opened it from the verified catalog.
    assert!(matches!(
        video::subscribe_workspace(&mut host, &owner, pending.request(), &mut [&mut feed]),
        Err(Error::Denied)
    ));
    let (mut owner_send, mut video) =
        subscribe(&mut host, &owner, &mut [&mut feed], &mut client, stamp, 1);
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
    let (mut viewer, view_stamp) = attach(&guest);
    let viewer_request = Pending::new(&mut viewer, view_stamp, 1).unwrap();
    assert!(matches!(
        video::subscribe_workspace(
            &mut host,
            &guest,
            viewer_request.request(),
            &mut [&mut feed]
        ),
        Err(Error::Denied)
    ));
    assert!(matches!(
        video::subscribe(&mut host, &guest, pending.request(), &mut [&mut feed]),
        Err(Error::Denied)
    ));
    let (mut viewer_send, mut view_video) = subscribe(
        &mut host,
        &guest,
        &mut [&mut feed],
        &mut viewer,
        view_stamp,
        1,
    );
    advance(&mut host, &mut feed);
    let wire = Loopback::new();
    let packets = send(&mut host, &owner, &mut feed, &mut owner_send[0], 1500);
    let view_key = viewer.focused().unwrap();
    assert!(matches!(
        view_video.receive(&viewer, view_key, &packets[0], 1),
        Err(Error::Invalid)
    ));
    let guest_packets = send(&mut host, &guest, &mut feed, &mut viewer_send[0], 1500);
    let q = receive(&wire, &mut view_video, &viewer, view_key, &guest_packets, 2);
    view_video
        .present(&mut viewer, q, |_, f| f.data()[512] == 127)
        .unwrap();
    assert!(work_input::Pending::new(&mut viewer, view_key).is_err());
    host.revoke("guest").unwrap();
    advance(&mut host, &mut feed);
    assert!(
        feed.deliver_video(&mut host, &mut viewer_send[0], 3000, |_, _, _| panic!())
            .is_err()
    );
    let owner_key = client.focused().unwrap();
    let p = receive(&wire, &mut video, &client, owner_key, &packets, 4);
    video
        .present(&mut client, p, |_, f| f.data()[512] == 127)
        .unwrap();
    let old = send(&mut host, &owner, &mut feed, &mut owner_send[0], 3000);
    client.disconnect();
    host.detach().unwrap();
    let resumed = host
        .resume(AttachRequest {
            device,
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation,
        })
        .unwrap()
        .attachment;
    let (mut app, _) = input::open(&calls, &mut host, &resumed, 119);
    let (mut new_client, stamp) = attach(&resumed);
    let (mut senders, mut new) = subscribe(
        &mut host,
        &resumed,
        &mut [&mut app],
        &mut new_client,
        stamp,
        1,
    );
    let key = new_client.focused().unwrap();
    assert!(matches!(
        new.receive(&new_client, key, &old[0], 5),
        Err(Error::Invalid)
    ));
    advance(&mut host, &mut app);
    let fresh = send(&mut host, &resumed, &mut app, &mut senders[0], 4500);
    let p = receive(&wire, &mut new, &new_client, key, &fresh, 6);
    new.present(&mut new_client, p, |_, f| f.data()[512] == 119)
        .unwrap();
}

/// Only the opt-in software codec test selects these two markers. Generate
/// the same closed two-picture GOP so the predicted picture depends on the
/// independent picture sent on this particular track.
pub(super) fn color_picture(marker: u8, key: bool) -> Vec<u8> {
    use std::process::{Command, Stdio};
    let color = match marker {
        120 => "red",
        121 => "blue",
        _ => unreachable!(),
    };
    let clip = Command::new("ffmpeg")
        .stdin(Stdio::null())
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:size=1280x720:rate=60"),
            "-vf",
            "drawbox=x=80:y=80:w=100:h=100:color=white:t=fill:enable=gte(n\\,1)",
            "-frames:v",
            "2",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-x264-params",
            "aud=1:keyint=60:scenecut=0",
            "-f",
            "h264",
            "pipe:1",
        ])
        .output()
        .expect("local ffmpeg with libx264");
    assert!(
        clip.status.success(),
        "{}",
        String::from_utf8_lossy(&clip.stderr)
    );
    let bytes = clip.stdout;
    let at = bytes
        .windows(5)
        .enumerate()
        .find(|(i, w)| *i > 0 && *w == [0, 0, 0, 1, 9])
        .unwrap()
        .0;
    if key {
        bytes[..at].to_vec()
    } else {
        bytes[at..].to_vec()
    }
}

fn decode_rgb(stream: &[u8]) -> Vec<u8> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("ffmpeg")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-threads",
            "1",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-threads",
            "1",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stream).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    result.stdout
}

pub(super) fn check_pixels(stream: &[u8], frame: u32, fill: [u8; 3]) {
    const RGB_BYTES: usize = 1280 * 720 * 3;
    let rgb = decode_rgb(stream);
    assert_eq!(rgb.len(), frame as usize * RGB_BYTES);
    let current = &rgb[rgb.len() - RGB_BYTES..];
    for (x, y) in [(0usize, 0usize), (120, 120), (640, 360), (1279, 719)] {
        let start = (1280 * y + x) * 3;
        let want = if frame == 2 && x == 120 {
            [255; 3]
        } else {
            fill
        };
        for (actual, expected) in current[start..start + 3].iter().zip(want) {
            assert!(actual.abs_diff(expected) <= 6, "incorrect decoded channel");
        }
    }
}

#[test]
#[ignore = "optional pixel verification with local ffmpeg and libx264"]
fn software_decoded_pixels_stay_in_their_windows_across_delta_frames() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut left, _) = input::open(&calls, &mut host, &owner, 120);
    let (mut right, _) = input::open(&calls, &mut host, &owner, 121);
    let (mut client, stamp) = attach(&owner);
    let mut tls = TcpPair::new(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut left, &mut right],
        &mut client,
        pending,
        false,
    );
    let wire = Loopback::new();
    let mut data = [Vec::new(), Vec::new()];
    for frame in 1..=2 {
        for (i, feed) in [&mut left, &mut right].into_iter().enumerate() {
            assert!(feed.run_due(&mut host).unwrap());
            let packets = send(&mut host, &owner, feed, &mut senders[i], frame * 1500);
            let surface = client.snapshot().unwrap().surfaces[i].key;
            let ticket = receive(
                &wire,
                &mut video,
                &client,
                surface,
                &packets,
                u64::from(frame) * 16_667,
            );
            video
                .present(&mut client, ticket, |track, picture| {
                    assert_eq!((track.video_width, track.video_height), (1280, 720));
                    assert_eq!(picture.number, frame);
                    data[i].extend_from_slice(picture.data());
                    let fill = if i == 0 { [255, 0, 0] } else { [0, 0, 255] };
                    check_pixels(&data[i], frame, fill);
                    true
                })
                .unwrap();
        }
    }
}

#[test]
fn saved_application_tracks_round_trip_only_fully_presented_approved_placements() {
    check_saved_tracks(127, None);
}

#[test]
fn saved_application_tracks_require_agreement_even_on_unused_monitors() {
    check_saved_tracks(119, Some(Error::Conflict));
}

#[test]
fn saved_application_tracks_refuse_drift_before_key_publication() {
    check_saved_tracks(116, Some(Error::Unavailable));
}

#[test]
fn saved_application_tracks_require_consistent_window_and_display_scale() {
    check_saved_tracks(117, Some(Error::Unavailable));
}

#[test]
fn saved_application_tracks_retire_queued_sibling_when_monitor_disappears() {
    check_saved_tracks(115, None);
}

#[test]
fn saved_application_tracks_withdrawing_one_app_fences_unpolled_siblings() {
    check_saved_tracks(114, None);
}

fn check_saved_tracks(marker: u8, refusal: Option<Error>) {
    use host::{
        AccessPath::Lan,
        catalog::{Approved, Endpoint, RestoreScene},
    };
    use nightjar_policy::{
        http::native_api::{
            workspace::{Application, Layout, Template, Workspace},
            workstation_workspaces::{Operation, Request, RestoreMode},
        },
        workstation::panel::{Action, Effect, Intent},
    };
    use std::sync::{Arc, Mutex};

    let root = tempfile::tempdir().unwrap();
    let super::PairedController {
        access,
        paired,
        calls,
        controller,
        owner,
        ..
    } = super::paired_controller(root.path());
    let auth = || access.control_evidence(std::slice::from_ref(&paired), &paired, Lan);
    let provider = controller.owned_session().unwrap().clone();
    let host = Arc::new(Mutex::new(controller));
    let endpoint = Endpoint::for_provider(root.path(), host.clone(), || {
        Some(Approved::from([
            (44, [11].into()),
            (45, Default::default()),
        ]))
    });
    let applications = [
        Application {
            id: 44,
            reopen: Some(11),
        },
        Application {
            id: 45,
            reopen: None,
        },
    ];
    let request = Request {
        attachment: owner.workspace_token(),
        generation: owner.generation,
        request_id: 1,
        operation: Operation::Save {
            expected_revision: 0,
            id: None,
            workspace: Workspace {
                name: "Review".into(),
                template: Template::Office,
                applications: applications.to_vec(),
            },
            layout: None,
        },
    };
    let saved = endpoint.sync(&request, auth).unwrap();
    let mut right = Layout::single_display(1920, 1080).displays[0];
    right.scale_pct = 200;
    let displays = [
        right,
        nightjar_policy::http::native_api::workspace::Display {
            id: 2,
            x: -1280,
            width: 1280,
            primary: false,
            ..right
        },
    ];
    let previous = Layout::single_display(800, 600);
    let scene = RestoreScene {
        attachment: &owner,
        worker: &provider.identity,
        displays: &previous.displays,
        running: &[44, 45],
        mode: RestoreMode::Resume,
    };
    let proposal = saved.entries[0]
        .plan_restore(saved.revision, scene.displays, scene.running, scene.mode)
        .unwrap();
    for (app, marker) in applications.into_iter().zip([marker, 118]) {
        calls
            .media
            .offers
            .lock()
            .unwrap()
            .0
            .register(provider.generation, app, u32::from(marker), marker)
            .unwrap();
    }
    let open = |id| {
        endpoint
            .open_running_window(&host, &proposal, scene, id, &auth)
            .unwrap()
    };
    let (mut first, mut second) = (open(44), open(45));
    let (mut client, stamp) = attach(&owner);
    let token = owner.workspace_token();
    let mut live = host.lock().unwrap();
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let result = video::subscribe_workspace(
        &mut *live,
        &owner,
        pending.request(),
        &mut [&mut first, &mut second],
    );
    if let Some(expected) = refusal {
        assert!(matches!(result,Err(error) if error == expected));
        assert!(client.snapshot().is_none());
        assert!(
            live.workstation()
                .unwrap()
                .validate_attachment(&owner)
                .is_ok()
        );
        return;
    }
    let (_, invite) = result.unwrap();
    // Video cannot create catalog access, even if the host granted control.
    assert!(matches!(
        pending.accept_workspace(&mut client, &token, invite),
        Err(Error::Denied)
    ));
    assert!(client.snapshot().is_none());
    let caps = super::super::super::catalog::capabilities();
    // Keep a real connection for scene projection. Catalog operations below
    // go directly through the host endpoint without a network listener.
    let shared = Arc::new(Mutex::new(client));
    let local = nightjar_core::http::HostClient::new(
        "127.0.0.1",
        1,
        Arc::new(nightjar_core::http::ClientIdentity::generate().unwrap()),
    )
    .unwrap();
    let connection = nightjar_core::workspaces::WorkspaceConnection::bind(
        &shared,
        stamp,
        &caps,
        &token,
        local,
        || {},
    )
    .unwrap();
    let mut client = shared.lock().unwrap();
    let pending = Pending::new(&mut client, stamp, 2).unwrap();
    let mut tls = TcpPair::new(&owner);
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        &mut live,
        &owner,
        &mut [&mut first, &mut second],
        &mut client,
        pending,
        true,
    );
    let wire = Loopback::new();
    for (index, feed) in [&mut first, &mut second].into_iter().enumerate() {
        let surface = client.snapshot().unwrap().surfaces[index].key;
        assert!(!feed.run_due(&mut live).unwrap());
        advance(&mut live, feed);
        let packets = send(&mut live, &owner, feed, &mut senders[index], 1500);
        let picture = receive(&wire, &mut video, &client, surface, &packets, 1);
        assert!(video.workspace_scene(&client).is_err());
        video
            .present(&mut client, picture, |_, frame| {
                frame.data()[512] == [marker, 118][index]
            })
            .unwrap();
    }
    if marker == 114 {
        advance(&mut live, &mut first);
        assert!(
            live.withdraw_local_application(provider.generation, 45)
                .unwrap()
        );
        // Do not touch the second feed. The approval change itself must
        // invalidate the first sender and any queued frame.
        assert_eq!(
            first.deliver_video(&mut live, &mut senders[0], 3000, |_, _, _| panic!(
                "sent after withdrawal"
            )),
            Err(Error::Stale)
        );
        assert!(
            live.workstation()
                .unwrap()
                .validate_attachment(&owner)
                .is_ok()
        );
        return;
    }
    if marker == 115 {
        let target = client.snapshot().unwrap().surfaces[1].key;
        client.focus_surface(target).unwrap();
        let pending = work_input::Pending::new(&mut client, target).unwrap();
        let (pending, req) = pending.negotiate(&client, tls.client()).unwrap();
        let (link, reply) = tls
            .request(&req, |s, r, send| {
                senders[1].bind_input_tls(&mut live, &mut second, s, r, send)
            })
            .unwrap();
        let mut input = pending.accept(&client, tls.client(), &reply).unwrap();
        let key = client.queue_key(4, true).unwrap();
        let record = input.dispatch(&mut client, key).unwrap();
        assert_eq!(
            senders[1].dispatch_input(&mut live, &mut second, link, &tls.send_to_server(&record)),
            Ok(Outcome::Delivered)
        );
        assert_eq!(client.held_inputs().len(), 1);
        // Queue the unaffected worker first. Losing the other worker's
        // display invalidates this complete layout before the next send.
        advance(&mut live, &mut second);
        assert!(first.run_due(&mut live).is_err());
        assert_eq!(
            second.deliver_video(&mut live, &mut senders[1], 3000, |_, _, _| panic!(
                "stale picture"
            )),
            Err(Error::Stale)
        );
        assert!(
            live.workstation()
                .unwrap()
                .validate_attachment(&owner)
                .is_ok()
        );
        assert_eq!(
            second.disconnect_input(link),
            Err(host::presentation::feed::input::Error::Stale)
        );
        client.stop_video();
        assert!(client.held_inputs().is_empty());
        assert!(video.workspace_scene(&client).is_err());

        // A new ordinary subscription to the unaffected app shows the
        // synthetic worker released the old key exactly once.
        let pending = Pending::new(&mut client, stamp, 3).unwrap();
        let (mut fresh, mut normal) = subscribe_paired(
            &mut tls,
            &mut live,
            &owner,
            &mut [&mut second],
            &mut client,
            pending,
            false,
        );
        advance(&mut live, &mut second);
        let packets = send(&mut live, &owner, &mut second, &mut fresh[0], 4500);
        let surface = client.snapshot().unwrap().surfaces[0].key;
        let picture = receive(&wire, &mut normal, &client, surface, &packets, 3000);
        normal
            .present(&mut client, picture, |_, frame| {
                frame.data()[FRAME_LEN - 5..FRAME_LEN] == [1, 0, 0, 0, 1]
            })
            .unwrap();
        assert!(normal.workspace_scene(&client).is_err());
        return;
    }
    drop(live);
    let (revision, current) = video.workspace_scene(&client).unwrap();
    assert_eq!(current.applications, applications);
    let layout = current.layout.clone();
    assert_eq!(layout.displays, displays);
    assert_eq!(layout.windows.len(), 2);
    assert_eq!(
        (
            layout.windows[0].app_id,
            layout.windows[0].x,
            layout.windows[0].display_id
        ),
        (44, 100, 1)
    );
    assert_eq!(
        (
            layout.windows[1].app_id,
            layout.windows[1].x,
            layout.windows[1].display_id
        ),
        (45, -1280, 2)
    );

    // The catalog owns its revision and derives the write from the approved scene.
    drop(client);
    assert!(connection.update_scene(revision, Some(current)).is_err());
    connection.update_video_scene(&video).unwrap();
    let mut client = shared.lock().unwrap();
    let Effect::Send(list) = client.workspace_controls().begin(None).unwrap() else {
        panic!()
    };
    let reply = endpoint.sync(list.request(), auth).unwrap();
    client.workspace_controls().finish(list, Ok(reply)).unwrap();
    let view = client.session().workspace_view().unwrap();
    let Effect::Send(update) = client
        .workspace_controls()
        .begin(Some(Action {
            version: view.version,
            action: Intent::Update {
                key: view.entries[0].key.clone(),
            },
        }))
        .unwrap()
    else {
        panic!()
    };
    let updated = endpoint.sync(update.request(), auth).unwrap();
    assert_eq!(updated.entries[0].workspace.applications, applications);
    assert_eq!(updated.entries[0].layout.as_ref(), Some(&layout));
    client
        .workspace_controls()
        .finish(update, Ok(updated))
        .unwrap();
    drop(client);
    drop(connection);
    let mut client = shared.lock().unwrap();
    assert!(video.workspace_scene(&client).is_err());
    client.stop_video();
    assert!(video.workspace_scene(&client).is_err());
    assert!(
        !client
            .session()
            .workspace_view()
            .is_some_and(|view| view.can_update)
    );
}

#[test]
fn tls_viewer_cannot_request_layout_or_input_and_loss_only_detaches_that_viewer() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, _) = input::open(&calls, &mut host, &owner, 127);
    let (mut client, stamp) = attach(&owner);
    let mut tls = TcpPair::new(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut sources, mut video) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut feed],
        &mut client,
        pending,
        false,
    );
    let wire = Loopback::new();
    let presentation = owner.presentation;
    host.grant(
        "guest",
        host::Permissions {
            viewer: Some(presentation),
            ..Default::default()
        },
    )
    .unwrap();
    let mut previous = None;
    for (index, delayed) in [false, true].into_iter().enumerate() {
        let guest = host
            .admit(AttachRequest {
                device: DeviceSession::new("guest", true, true),
                role: host::Role::Viewer,
                path: host::AccessPath::Lan,
                presentation,
            })
            .unwrap();
        let mut viewing = TcpPair::new(&guest);
        let (mut viewer, selection) = attach(&guest);
        let denied = Pending::new(&mut viewer, selection, 1).unwrap();
        assert!(denied.negotiate(&viewer, viewing.client(), true).is_err());
        let pending = Pending::new(&mut viewer, selection, 2).unwrap();
        let (mut routes, mut received) = subscribe_paired(
            &mut viewing,
            &mut host,
            &guest,
            &mut [&mut feed],
            &mut viewer,
            pending,
            false,
        );
        if let Some(old) = &previous {
            assert!(host.member_lost(old).unwrap().is_empty());
        }
        let visible = viewer.focused().unwrap();
        advance(&mut host, &mut feed);
        let packets = send(&mut host, &guest, &mut feed, &mut routes[0], 1500);
        let picture = receive(&wire, &mut received, &viewer, visible, &packets, 1);
        received
            .present(&mut viewer, picture, |_, f| f.data()[512] == 127)
            .unwrap();
        assert!(work_input::Pending::new(&mut viewer, visible).is_err());
        let id = viewing.server.connection_id();
        let local = viewing.client.connection_id();
        viewing.disconnect();
        assert!(received.receive(&viewer, visible, &packets[0], 3).is_err());
        assert!(!viewer.controller_lost(&local).is_empty());
        if !delayed {
            assert_eq!(host.member_lost(&id).unwrap().disconnect, Some(guest.id));
        }
        // The next host operation must collect a lost viewer even if its
        // close callback hasn't run. The controller's keys remain valid.
        let packets = send(
            &mut host,
            &owner,
            &mut feed,
            &mut sources[0],
            1500 + index as u32 * 1500,
        );
        let key = client.focused().unwrap();
        let frame = receive(
            &wire,
            &mut video,
            &client,
            key,
            &packets,
            index as u64 * 16_666 + 1,
        );
        video
            .present(&mut client, frame, |_, f| f.data()[512] == 127)
            .unwrap();
        let ws = host.workstation().unwrap();
        assert!(ws.validate_attachment(&owner).is_ok());
        assert!(ws.validate_attachment(&guest).is_err());
        previous = Some(id);
    }
}

#[test]
fn tls_loss_fences_video_audio_clipboard_and_held_input_together() {
    use nightjar_core::{
        work_audio::{self, Direction::Playback},
        work_clipboard::{self, Access, Format, Item, Revision},
    };
    use std::time::Instant;

    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let mut grants = host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    grants.peripherals.insert(host::PeripheralClass::Playback);
    grants.clipboard_write = true;
    host.grant("device", grants).unwrap();
    let (mut feed, _) = input::open(&calls, &mut host, &owner, 127);
    let (mut client, stamp) = attach(&owner);
    let mut tls = TcpPair::new(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut feed],
        &mut client,
        pending,
        false,
    );
    let key = client.focused().unwrap();
    assert!(client.begin_clipboard(stamp).is_err());
    assert!(work_audio::Pending::for_windows(&mut client, stamp, Playback).is_err());
    advance(&mut host, &mut feed);
    let wire = Loopback::new();
    let packets = send(&mut host, &owner, &mut feed, &mut senders[0], 1500);
    let pic = receive(&wire, &mut video, &client, key, &packets, 1);
    video
        .present(&mut client, pic, |_, f| f.data()[512] == 127)
        .unwrap();

    let (pending, req) = work_audio::Pending::for_windows(&mut client, stamp, Playback)
        .unwrap()
        .negotiate(client.session(), tls.client())
        .unwrap();
    let (audio_link, reply) = tls
        .request(&req, |s, r, send| host.bind_audio_tls(&owner, s, r, send))
        .unwrap();
    let mut speaker = pending
        .accept(client.session(), tls.client(), &reply)
        .unwrap();
    let access = Access {
        read: false,
        write: true,
        files_read: false,
        files_write: false,
    };
    let binding = client.begin_clipboard(stamp).unwrap();
    let (pending, req) = work_clipboard::Pending::new(client.session(), binding, access)
        .unwrap()
        .negotiate(client.session(), tls.client())
        .unwrap();
    let (clip_link, reply) = tls
        .request(&req, |s, r, send| {
            host.bind_clipboard_tls(&owner, s, r, send)
        })
        .unwrap();
    let rev = |n| Revision::new(n).unwrap();
    let mut clip = pending
        .accept(client.session(), tls.client(), &reply, rev(1))
        .unwrap();
    let (pending, req) = work_input::Pending::new(&mut client, key)
        .unwrap()
        .negotiate(&client, tls.client())
        .unwrap();
    let (input_link, reply) = tls
        .request(&req, |s, r, send| {
            senders[0].bind_input_tls(&mut host, &mut feed, s, r, send)
        })
        .unwrap();
    let mut input = pending.accept(&client, tls.client(), &reply).unwrap();

    // Keep a key held and leave one delivery pending for each of the other channels.
    let down = client.queue_key(4, true).unwrap();
    let packet = input.dispatch(&mut client, down).unwrap();
    assert_eq!(
        senders[0].dispatch_input(
            &mut host,
            &mut feed,
            input_link,
            &tls.send_to_server(&packet)
        ),
        Ok(Outcome::Delivered)
    );
    assert_eq!(client.held_inputs().len(), 1);
    let up = client.queue_key(4, false).unwrap();
    advance(&mut host, &mut feed);
    let packets = send(&mut host, &owner, &mut feed, &mut senders[0], 3000);
    let delayed_frame = receive(&wire, &mut video, &client, key, &packets, 2);
    let record = host.playback(&owner, audio_link).unwrap().unwrap();
    let now = Instant::now();
    speaker
        .receive_playback(client.session(), &tls.send_to_client(&record), now)
        .unwrap();
    let record = clip
        .copy(client.session(), rev(2), Format::Text, |_, _| {
            Ok(Item::Text("synthetic".into()))
        })
        .unwrap();
    let delayed_paste = tls.send_to_server(&record);
    let client_id = tls.client.connection_id();
    let server_id = tls.server.connection_id();
    tls.disconnect();

    // The transport can disappear before either endpoint runs its close callback.
    assert!(input.dispatch(&mut client, up).is_err());
    assert!(
        video
            .present(&mut client, delayed_frame, |_, _| panic!("late picture"))
            .is_err()
    );
    assert!(
        speaker
            .play(client.session(), now, |_| panic!("late sound"))
            .is_err()
    );
    assert!(
        clip.copy(client.session(), rev(3), Format::Text, |_, _| panic!(
            "late read"
        ))
        .is_err()
    );
    assert!(
        host.paste_clipboard(&owner, clip_link, rev(1), &delayed_paste)
            .is_err()
    );
    assert!(host.playback(&owner, audio_link).is_err());
    assert!(!client.controller_lost(&client_id).is_empty());
    host.member_lost(&server_id).unwrap();
    assert!(client.held_inputs().is_empty());
    assert_eq!(client.queued_len(), 0);
    assert!(client.snapshot().is_none());
    assert_eq!(host.phase(), host::provider::CoordinatorPhase::Detached);
    assert!(host.owned_session().is_some());
}

#[test]
fn tls_superseded_video_reply_cannot_replace_the_displayed_window() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut original, _) = input::open(&calls, &mut host, &owner, 127);
    let (mut alternate, _) = input::open(&calls, &mut host, &owner, 118);
    let (mut client, stamp) = attach(&owner);
    let mut tls = Connection::new(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut senders, mut first) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut original],
        &mut client,
        pending,
        false,
    );
    let key = client.focused().unwrap();
    advance(&mut host, &mut original);
    let packets = send(&mut host, &owner, &mut original, &mut senders[0], 1500);
    let wire = Loopback::new();
    let pic = receive(&wire, &mut first, &client, key, &packets, 1);
    first
        .present(&mut client, pic, |_, f| f.data()[512] == 127)
        .unwrap();

    // Let the host answer, but change the selection before Nightjar handles the reply.
    let (late, request) = Pending::new(&mut client, stamp, 2)
        .unwrap()
        .negotiate(&client, &mut tls.client, false)
        .unwrap();
    let record = tls.send_to_server(&request);
    let mut reply = Vec::new();
    let mut skipped = video::subscribe_tls(
        &mut host,
        &owner,
        &mut tls.server,
        &record,
        &mut [&mut alternate],
        |bytes| {
            reply.extend_from_slice(bytes);
            true
        },
    )
    .unwrap();
    let received = tls.send_to_client(&reply);
    let newer = Pending::new(&mut client, stamp, 3).unwrap();
    assert!(matches!(
        late.accept(&mut client, &mut tls.client, &received),
        Err(Error::Stale)
    ));
    assert_eq!(client.focused(), Some(key));
    assert_eq!(client.snapshot().unwrap().revision, 1);

    let (mut senders, mut fresh) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut original],
        &mut client,
        newer,
        false,
    );
    assert_eq!(client.snapshot().unwrap().revision, 3);
    let replacement = client.focused().unwrap();
    assert_ne!(replacement, key);
    assert!(work_input::Pending::new(&mut client, key).is_err());
    advance(&mut host, &mut alternate);
    assert_eq!(
        alternate.deliver_video(&mut host, &mut skipped[0], 3000, |_, _, _| panic!(
            "late window"
        )),
        Err(Error::Stale)
    );
    advance(&mut host, &mut original);
    let packets = send(&mut host, &owner, &mut original, &mut senders[0], 3000);
    let pic = receive(&wire, &mut fresh, &client, replacement, &packets, 2);
    fresh
        .present(&mut client, pic, |_, f| f.data()[512] == 127)
        .unwrap();
}

#[test]
fn tls_failed_video_reply_retires_the_route_and_requires_a_newer_subscription() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, _) = input::open(&calls, &mut host, &owner, 127);
    let (mut client, stamp) = attach(&owner);
    let mut tls = Connection::new(&owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut old, _video) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut feed],
        &mut client,
        pending,
        false,
    );
    let key = client.focused().unwrap();
    let begin = |client: &mut WindowController, tls: &mut Connection| {
        let pending = Pending::new(client, stamp, 2).unwrap();
        let (_, req) = pending.negotiate(client, &mut tls.client, false).unwrap();
        tls.send_to_server(&req)
    };
    let failed = begin(&mut client, &mut tls);
    assert_eq!(
        video::subscribe_tls(
            &mut host,
            &owner,
            &mut tls.server,
            &failed,
            &mut [&mut feed],
            |_| false
        )
        .err(),
        Some(Error::Unavailable)
    );
    let same_revision = begin(&mut client, &mut tls);
    for record in [failed, same_revision] {
        assert_eq!(
            video::subscribe_tls(
                &mut host,
                &owner,
                &mut tls.server,
                &record,
                &mut [&mut feed],
                |_| panic!("retired reply")
            )
            .err(),
            Some(Error::Stale)
        );
    }
    assert_eq!(client.focused(), Some(key));
    advance(&mut host, &mut feed);
    assert_eq!(
        feed.deliver_video(&mut host, &mut old[0], 1500, |_, _, _| panic!(
            "old subscription"
        )),
        Err(Error::Stale)
    );
    let pending = Pending::new(&mut client, stamp, 3).unwrap();
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        &mut host,
        &owner,
        &mut [&mut feed],
        &mut client,
        pending,
        false,
    );
    let new = client.focused().unwrap();
    assert_ne!(new, key);
    advance(&mut host, &mut feed);
    let packets = send(&mut host, &owner, &mut feed, &mut senders[0], 3000);
    let pic = receive(&Loopback::new(), &mut video, &client, new, &packets, 1);
    video
        .present(&mut client, pic, |_, f| f.data()[512] == 127)
        .unwrap();
}

#[test]
fn replacing_a_layout_with_a_held_key_requires_the_worker_release_reply() {
    use std::sync::atomic::Ordering::SeqCst;
    for lost in [false, true] {
        let (calls, mut host, _, live) = connected();
        let owner = live.attachment;
        let (mut feed, _) = input::open(&calls, &mut host, &owner, 127);
        let (mut client, stamp) = attach(&owner);
        let (mut senders, mut video) =
            subscribe(&mut host, &owner, &mut [&mut feed], &mut client, stamp, 1);
        advance(&mut host, &mut feed);
        let key = client.focused().unwrap();
        let packets = send(&mut host, &owner, &mut feed, &mut senders[0], 1500);
        let wire = Loopback::new();
        let frame = receive(&wire, &mut video, &client, key, &packets, 1);
        video
            .present(&mut client, frame, |_, f| f.data()[512] == 127)
            .unwrap();
        let pending = work_input::Pending::new(&mut client, key).unwrap();
        let (link, invite) = senders[0]
            .bind_input(&mut host, &mut feed, pending.request())
            .unwrap();
        let mut input = pending
            .accept(&client, &owner.workspace_token(), invite)
            .unwrap();
        let down = client.queue_key(4, true).unwrap();
        let record = input.dispatch(&mut client, down).unwrap();
        assert_eq!(
            senders[0].dispatch_input(&mut host, &mut feed, link, &record),
            Ok(Outcome::Delivered)
        );
        let next = Pending::new(&mut client, stamp, 2).unwrap();
        calls.media.lose_input_reply.store(lost, SeqCst);
        let result = video::subscribe(&mut host, &owner, next.request(), &mut [&mut feed]);
        assert!(!calls.media.lose_input_reply.load(SeqCst));
        if lost {
            assert!(matches!(result, Err(Error::Unavailable)));
            assert_eq!(host.phase(), host::provider::CoordinatorPhase::Blocked);
            assert!(host.published_frame().is_none());
            assert_eq!(calls.media.reaped.load(SeqCst), 1);
        } else {
            let (mut fresh, invite) = result.unwrap();
            let (mut player, _) = next
                .accept(&mut client, &owner.workspace_token(), invite)
                .unwrap();
            let key = client.focused().unwrap();
            advance(&mut host, &mut feed);
            let packets = send(&mut host, &owner, &mut feed, &mut fresh[0], 3000);
            let frame = receive(&wire, &mut player, &client, key, &packets, 2);
            player
                .present(&mut client, frame, |_, f| {
                    f.data()[FRAME_LEN - 5..FRAME_LEN] == [1, 0, 0, 0, 1]
                })
                .unwrap();
        }
        assert!(
            senders[0]
                .dispatch_input(&mut host, &mut feed, link, &record)
                .is_err()
        );
    }
}
