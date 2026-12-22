//! Test-only adapter between the two Work policies and existing media transports.
//! The isolation evidence, negotiation, scope mapping and keys are fixtures. No
//! production worker can use this to authorize a session or send media.

#[path = "round_trip/catalog.rs"]
mod catalog;
#[path = "round_trip/desktop.rs"]
mod desktop;
#[path = "round_trip/windows.rs"]
mod windows;

use butterpollo_crypto::aead_media::MediaSuite;
use butterpollo_media_policy::packet::{AudioPacketizer, VideoPacketizer};
use butterpollo_session::workstation as host;
use nightjar_core::{
    audio::{AudioConfig, AudioOutput, AudioReceiver},
    sdp::VIDEO_FORMAT_H264,
    video::{FrameType, VideoConfig, VideoEvent, VideoReceiver},
};
use nightjar_policy::workstation as client;
use std::{net::UdpSocket, time::Duration};

fn evidence(sample: u64) -> host::IsolationEvidence {
    host::IsolationEvidence {
        sample,
        session: host::SessionEvidence {
            target: host::SessionIdentity {
                provider: "test".into(),
                session_id: 2,
                account: "test".into(),
                logon_id: 1,
                desktop: "test".into(),
                worker_pid: 42,
                worker_created: 1,
            },
            target_active: true,
            console_account: "test".into(),
            console_session_id: 1,
            console_active: true,
        },
        media: host::MediaBoundary {
            display_lease: 13,
            audio_lease: 11,
            display_bound: true,
            audio_bound: true,
        },
        input: host::InputBoundary {
            desktop_lease: 12,
            targets_worker: true,
            console_isolated: true,
            supported: true,
        },
        clipboard: host::ClipboardBoundary {
            clipboard_lease: 14,
            isolated: true,
        },
        device: host::DeviceBoundary {
            device_lease: 15,
            isolated: true,
        },
    }
}

// One explicit mapping between the host UUID and a client-local opaque ID.
const SCOPE: client::Scope = client::Scope {
    presentation: client::PresentationId::new(1),
    role: client::Role::Control,
};

fn accept(
    host: &host::Workstation,
    client: &mut client::WorkSession,
    request: client::AttachRequest,
    attachment: &host::Attachment,
) -> client::FrameStamp {
    host.validate_attachment(attachment).unwrap();
    let role = match attachment.role {
        host::Role::Control => client::Role::Control,
        host::Role::Viewer => client::Role::Viewer,
    };
    client
        .receive_attachment(client::AttachmentResponse {
            request: request.request,
            selection_revision: request.selection_revision,
            result: client::AttachmentResult::Affirmative {
                scope: client::Scope {
                    role,
                    presentation: SCOPE.presentation,
                },
                generation: attachment.generation,
                isolation_verified: host.isolation().is_some(),
            },
        })
        .unwrap();
    client::FrameStamp {
        generation: attachment.generation,
        selection_revision: request.selection_revision,
        presentation: request.scope.presentation,
    }
}

pub(super) struct Loopback {
    host: host::Workstation,
    client: client::WorkSession,
    attachment: host::Attachment,
    stamp: client::FrameStamp,
    sender: VideoPacketizer,
    receiver: VideoReceiver,
    tx: UdpSocket,
    rx: UdpSocket,
}

fn video_receiver(key: [u8; 16]) -> VideoReceiver {
    VideoReceiver::new(VideoConfig {
        format: VIDEO_FORMAT_H264,
        packet_size: 1392,
        app_version: [7, 1, 431, -1],
        rfi: true,
        pyrowave_records: false,
        colorspace: 1,
        encryption_key: Some(key),
        early_chunks: false,
        capture_timing: false,
    })
}

impl Loopback {
    pub(super) fn new() -> Self {
        let mut host = host::Workstation::start(
            evidence(1).verify().unwrap(),
            host::LockPolicy::DisconnectOnLock,
        );
        let presentation = host::PresentationId::new();
        host.grant(
            "device",
            host::Permissions {
                viewer: Some(presentation),
                control: true,
                ..Default::default()
            },
        );
        let mut client = client::WorkSession::new();
        client.negotiate(client::WorkOffer::Compatible);
        Self::attach(host, client, presentation, [1; 16])
    }

    fn attach(
        mut host: host::Workstation,
        mut client: client::WorkSession,
        presentation: host::PresentationId,
        key: [u8; 16],
    ) -> Self {
        let request = client.begin_attach(SCOPE).unwrap().request;
        let attachment = host
            .admit(
                "device",
                host::Role::Control,
                host::AccessPath::Lan,
                presentation,
            )
            .unwrap();
        let stamp = accept(&host, &mut client, request, &attachment);
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        rx.connect(tx.local_addr().unwrap()).unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let sender = VideoPacketizer {
            sequence: 0,
            iv_counter: 0,
            frame: 1,
            packet_size: 1392,
            fec_percent: 0,
            min_fec: 0,
            key: Some(key),
        };
        let receiver = video_receiver(key);
        Self {
            host,
            client,
            attachment,
            stamp,
            sender,
            receiver,
            tx,
            rx,
        }
    }

    fn datagram(&self, packet: &[u8], datagram: &mut [u8]) -> usize {
        assert_eq!(self.tx.send(packet).unwrap(), packet.len());
        let size = self.rx.recv(datagram).unwrap();
        assert_eq!(size, packet.len());
        size
    }

    fn receive(&mut self, packet: &[u8], events: &mut Vec<VideoEvent>) {
        let mut datagram = [0; 2048];
        let size = self.datagram(packet, &mut datagram);
        self.receiver.receive(
            &datagram[..size],
            u64::from(self.sender.frame) * 16_666,
            events,
        );
    }

    pub(super) fn deliver(&mut self, bytes: &[u8], idr: bool) -> Vec<u8> {
        self.host
            .validate_presentation_frame(
                &self.attachment,
                &host::PresentationFrame {
                    presentation: self.attachment.presentation,
                    secure_prompt: false,
                },
            )
            .unwrap();
        let number = self.sender.frame;
        let packets = self.sender.encode(bytes, idr, number * 1500, 1000).unwrap();
        let mut events = Vec::new();
        for packet in packets {
            self.receive(&packet, &mut events);
        }
        let mut frames = events.iter().filter_map(|event| match event {
            VideoEvent::Frame(frame) => Some(frame),
            _ => None,
        });
        let frame = frames
            .next()
            .expect("Nightjar did not reassemble the frame");
        assert!(frames.next().is_none());
        assert_eq!(frame.number, number);
        assert_eq!(frame.frame_type == FrameType::Idr, idr);
        assert!(!frame.data().is_empty());
        self.client.accept_frame(self.stamp).unwrap();
        frame.data().to_owned()
    }
}

// Exercise the real audio transport with synthetic PCM in memory. No device,
// microphone or renderer is opened. Key material is separate from video.
fn audio_pair(key: [u8; 16]) -> (AudioPacketizer, AudioReceiver) {
    let suite = MediaSuite::ChaCha20Poly1305;
    let mut sender = AudioPacketizer::with_aead(key, 7, suite, 5);
    sender.set_redundant(false);
    let mut receiver = AudioReceiver::new(AudioConfig {
        packet_duration_ms: 5,
        encryption: None,
    });
    receiver.enable_aead(suite, key, 7);
    (sender, receiver)
}

#[test]
fn audio_route_loss_fences_in_flight_playback_and_input_across_recovery() {
    let mut work = Loopback::new();
    let playback = host::ActionKind::Peripheral(host::PeripheralClass::Playback);
    let mic = host::ActionKind::Peripheral(host::PeripheralClass::Microphone);
    assert!(work.host.queue(&work.attachment, playback).is_err());
    let mut permissions = work.host.permissions("device").unwrap().clone();
    permissions.allow_peripheral(host::PeripheralClass::Playback);
    work.host.grant("device", permissions);
    assert!(work.host.queue(&work.attachment, mic).is_err());

    let (mut encoder, mut receiver) = audio_pair([11; 16]);
    let (mut other, _) = audio_pair([12; 16]);
    let mut buffered = Vec::new();
    let mut wire = [0; 2048];
    let mut now = 0;
    for index in 0..8u8 {
        let ticket = work.host.queue(&work.attachment, playback).unwrap();
        let sample = evidence(u64::from(index) + 2);
        assert_eq!(work.host.dispatch(ticket, Some(&sample)), Ok(playback));
        // Feed an unrelated stream with the same packet numbers first.
        // Authentication failure must leave the legitimate packet usable.
        let foreign = other.encode(&[0xee; 960]).unwrap();
        let size = work.datagram(&foreign[0], &mut wire);
        receiver.receive(&wire[..size], now, &mut |_| panic!("foreign audio"));
        for packet in encoder.encode(&[index; 960]).unwrap() {
            let size = work.datagram(&packet, &mut wire);
            now += 1_000;
            receiver.receive(&wire[..size], now, &mut |out| {
                if let AudioOutput::Packet(bytes) = out {
                    work.client.validate_playback(work.stamp).unwrap();
                    buffered.push((work.stamp, bytes.to_owned()));
                }
            });
            receiver.receive_timeout();
        }
    }
    assert_eq!(receiver.stats().decrypt_failures, 8);
    assert_eq!(buffered.len(), 4);
    for (index, (_, bytes)) in buffered.iter().enumerate() {
        assert_eq!(bytes, &[4 + index as u8; 960]);
    }

    let authorized = work.host.queue(&work.attachment, playback).unwrap();
    assert_eq!(
        work.host.dispatch(authorized, Some(&evidence(10))),
        Ok(playback)
    );
    let delayed = encoder.encode(&[9; 960]).unwrap();
    let pending = work.host.queue(&work.attachment, playback).unwrap();
    let action = work
        .host
        .queue(&work.attachment, host::ActionKind::Input)
        .unwrap();
    work.client.accept_frame(work.stamp).unwrap();
    let input = work.client.queue_input().unwrap();
    let mut changed = evidence(11);
    changed.media.audio_lease += 1;
    let (reason, cleanup) = work.host.dispatch(pending, Some(&changed)).unwrap_err();
    assert_eq!(reason, host::Refusal::IsolationLost);
    assert!(cleanup.release_input && cleanup.detach_peripherals && cleanup.stop_media);
    let local = work.client.lose(client::LossReason::IsolationLost);
    assert!(local.stop_media && local.release_input && local.keep_work_running);
    assert!(work.host.dispatch(action, None).is_err());
    assert!(work.client.dispatch_input(input).is_err());
    assert!(work.client.validate_playback(work.stamp).is_err());
    assert!(work.host.recover(&evidence(11)).is_err());
    work.host.recover(&evidence(12)).unwrap();
    work.client.negotiate(client::WorkOffer::Compatible);
    let mut next = Loopback::attach(
        work.host,
        work.client,
        work.attachment.presentation,
        [2; 16],
    );
    for (stamp, _) in buffered {
        assert!(next.client.validate_playback(stamp).is_err());
    }
    // A delayed encrypted block must also fail against the new receiver,
    // even if it arrives after the new attachment is already authorized.
    let (mut fresh_sender, mut fresh_receiver) = audio_pair([13; 16]);
    let size = next.datagram(&delayed[0], &mut wire);
    fresh_receiver.receive(&wire[..size], now + 5_000, &mut |_| panic!("old audio"));
    assert_eq!(fresh_receiver.stats().decrypt_failures, 1);
    // Positive control. The new key and owner work, including the first
    // block that the receiver authenticates during startup buffering.
    let fresh = next.host.queue(&next.attachment, playback).unwrap();
    assert_eq!(next.host.dispatch(fresh, Some(&evidence(13))), Ok(playback));
    let packet = fresh_sender.encode(&[10; 960]).unwrap();
    let size = next.datagram(&packet[0], &mut wire);
    fresh_receiver.receive(&wire[..size], now + 10_000, &mut |_| {});
    assert_eq!(fresh_receiver.stats().decrypt_failures, 1);
    next.client.validate_playback(next.stamp).unwrap();
}

#[test]
fn encrypted_video_resumes_without_accepting_retired_media_or_input() {
    // Synthetic Annex B framing for the parser. The Windows smoke test supplies real H.264.
    let mut idr = vec![
        0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, 0, 0, 0, 1, 0x65,
    ];
    idr.resize(5000, 0xab);
    let mut old = Loopback::new();
    old.deliver(&idr, true);
    let delayed = old.sender.encode(&idr, true, 3000, 1000).unwrap();
    let input = old.client.queue_input().unwrap();
    let action = old
        .host
        .queue(&old.attachment, host::ActionKind::Input)
        .unwrap();
    assert!(old.host.disconnect("device").clear_frames);
    let outcome = old.client.disconnect();
    assert!(outcome.effects.clear_frames && !outcome.signed_out);
    old.host.resume(&evidence(2)).unwrap();
    let mut fresh = Loopback::attach(old.host, old.client, old.attachment.presentation, [2; 16]);
    assert!(fresh.host.validate_attachment(&old.attachment).is_err());
    assert!(fresh.client.accept_frame(old.stamp).is_err());
    assert!(fresh.host.dispatch(action, None).is_err());
    assert!(fresh.client.dispatch_input(input).is_err());
    let mut events = Vec::new();
    fresh.receive(&delayed[0], &mut events);
    assert_eq!(fresh.receiver.stats().decrypt_failures, 1);
    assert!(!events.iter().any(|e| matches!(e, VideoEvent::Frame(_))));
    fresh.deliver(&idr, true);
    assert!(fresh.host.isolation_lost().clear_frames);
    assert!(
        fresh
            .client
            .lose(client::LossReason::IsolationLost)
            .clear_frames
    );
    assert!(fresh.host.validate_attachment(&fresh.attachment).is_err());
    assert!(fresh.client.accept_frame(fresh.stamp).is_err());
    assert!(fresh.client.queue_input().is_err());
}

#[test]
fn viewer_must_request_control_after_both_old_attachments_are_fenced() {
    let mut first = Loopback::new();
    let presentation = first.attachment.presentation;
    let host = &mut first.host;
    host.grant(
        "second",
        host::Permissions {
            viewer: Some(presentation),
            control: true,
            ..Default::default()
        },
    );
    let mut second = client::WorkSession::new();
    second.negotiate(client::WorkOffer::Compatible);
    let watch = second
        .begin_attach(client::Scope {
            role: client::Role::Viewer,
            ..SCOPE
        })
        .unwrap()
        .request;
    let viewer = host
        .admit(
            "second",
            host::Role::Viewer,
            host::AccessPath::Lan,
            presentation,
        )
        .unwrap();
    let old_stamp = accept(host, &mut second, watch, &viewer);
    second.accept_frame(old_stamp).unwrap();
    assert!(
        host.validate_presentation_frame(
            &viewer,
            &host::PresentationFrame {
                presentation,
                secure_prompt: true
            }
        )
        .is_err()
    );
    assert!(host.queue(&viewer, host::ActionKind::Input).is_err());
    assert!(second.queue_input().is_err());
    let old_action = host
        .queue(&first.attachment, host::ActionKind::Input)
        .unwrap();
    first.client.accept_frame(first.stamp).unwrap();
    let old_input = first.client.queue_input().unwrap();
    let handoff = host
        .handoff_control(
            &first.attachment,
            "second",
            host::AccessPath::Lan,
            presentation,
            |effects| {
                assert_eq!(effects.disconnect, Some(first.attachment.id));
                assert_eq!(effects.replaced_viewer, Some(viewer.id));
                assert!(effects.clear_frames && effects.release_input);
                for (client, stamp) in [(&mut first.client, first.stamp), (&mut second, old_stamp)]
                {
                    let dropped = client
                        .handoff(stamp.generation, stamp.selection_revision)
                        .unwrap();
                    assert!(dropped.clear_frames && dropped.stop_media);
                }
                true
            },
        )
        .unwrap();
    assert_eq!(handoff.attachment.generation, viewer.generation);
    assert!(host.validate_attachment(&viewer).is_err());
    assert!(host.dispatch(old_action, None).is_err());
    assert!(first.client.dispatch_input(old_input).is_err());
    assert!(first.client.accept_frame(first.stamp).is_err());
    assert!(second.queue_input().is_err());
    let control = second.begin_attach(SCOPE).unwrap().request;
    let stamp = accept(host, &mut second, control, &handoff.attachment);
    assert!(second.accept_frame(old_stamp).is_err());
    second.accept_frame(stamp).unwrap();
    let input = second.queue_input().unwrap();
    second.dispatch_input(input).unwrap();
    let action = host
        .queue(&handoff.attachment, host::ActionKind::Input)
        .unwrap();
    assert_eq!(
        host.dispatch(action, Some(&evidence(2))).unwrap(),
        host::ActionKind::Input
    );
    assert!(
        host.queue(&handoff.attachment, host::ActionKind::Terminal)
            .is_err()
    );
}

#[test]
fn idle_capture_wakes_on_authorized_input_and_delivers_a_fresh_encrypted_frame() {
    use butterpollo_media_policy::workstation::{
        Activity, CaptureAction, DecisionReason, NegotiatedCaps, Sample, WorkstationGovernor,
    };
    let mut ws = Loopback::new();
    let directory = tempfile::tempdir().unwrap();
    let access = host::access::AccessStore::new(directory.path());
    access
        .update(
            &[],
            host::access::Update::Profile {
                expected_revision: 0,
                profile: host::access::Profile::ProtectLocalGaming,
            },
        )
        .unwrap();
    let persisted = host::access::AccessStore::new(directory.path())
        .snapshot(&[])
        .unwrap();
    let mut governor = WorkstationGovernor::new(
        NegotiatedCaps {
            min_fps: 15,
            max_fps: 60,
            min_bitrate_kbps: 2_000,
            max_bitrate_kbps: 18_000,
            full_chroma: true,
        },
        persisted.profile.into(),
        Default::default(),
    );
    let mut picture = vec![
        0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, 0, 0, 0, 1, 0x65,
    ];
    picture.resize(2000, 0xab);
    ws.deliver(&picture, true);
    let unchanged = Sample {
        activity: Activity::NONE,
        ..Default::default()
    };
    governor.observe(Duration::ZERO, unchanged).unwrap();
    let before = governor
        .observe(Duration::from_millis(499), unchanged)
        .unwrap();
    assert_eq!(before.action, CaptureAction::Encode);
    let idle = governor
        .observe(Duration::from_millis(500), unchanged)
        .unwrap();
    assert_eq!(idle.action, CaptureAction::SkipDuplicate);
    let input = ws.client.queue_input().unwrap();
    ws.client.dispatch_input(input).unwrap();
    let action = ws
        .host
        .queue(&ws.attachment, host::ActionKind::Input)
        .unwrap();
    let delivered = ws.host.dispatch(action, Some(&evidence(2))).unwrap();
    let wake = governor
        .wake(
            Duration::from_millis(501),
            Activity {
                input: delivered == host::ActionKind::Input,
                ..Activity::NONE
            },
        )
        .unwrap();
    assert_eq!(wake.action, CaptureAction::Encode);
    assert_eq!(wake.reason, DecisionReason::WakeOnInput);
    assert!(wake.preserve_native_resolution && wake.preserve_full_chroma);
    // The transport can pad the final FEC block. Check the marker inside the payload.
    let marker = [0x64, 0x71, 0xae, 0xfe, 0xb7, 0x42];
    picture[512..518].copy_from_slice(&marker);
    let frame = ws.deliver(&picture, true);
    assert!(frame.windows(marker.len()).any(|bytes| bytes == marker));
    assert!(ws.host.dispatch(action, Some(&evidence(3))).is_err());
}
