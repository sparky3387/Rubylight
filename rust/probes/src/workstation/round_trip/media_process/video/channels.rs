//! Exercise the private application loops with a separate synthetic video and
//! input worker, disposable TLS identities, and in-memory audio and clipboard.

#[cfg(test)]
#[path = "channels/endurance.rs"]
mod endurance;
#[path = "channels/interleaved.rs"]
mod interleaved;

use super::super::super::clipboard::image;
use super::*;
use host::connection::Member;
use nightjar_core::{
    work_audio::{
        Block,
        Direction::{Microphone, Playback},
    },
    work_clipboard::{Access, Format, Item, Revision},
    work_connection::{Channels, Error as ChannelError, Event, Route, Service},
};
use nightjar_policy::workstation::windows::PointerAction;
use std::sync::Arc;

struct Pair<S: WindowSource> {
    calls: Arc<super::super::Calls>,
    host: TestHost,
    owner: host::Attachment,
    member: Member,
    feed: Feed<S>,
    sender: Sender,
    client: WindowController,
    channels: Channels,
    video: Video,
    key: SurfaceKey,
    picture: u32,
}

fn rev(n: u64) -> Revision {
    Revision::new(n).unwrap()
}

fn paired() -> Pair<impl WindowSource<Encoded = AccessUnit>> {
    paired_with(127)
}

fn paired_with(marker: u8) -> Pair<impl WindowSource<Encoded = AccessUnit>> {
    paired_timeout(marker, std::time::Duration::from_secs(5))
}

fn paired_timeout(
    marker: u8,
    timeout: std::time::Duration,
) -> Pair<impl WindowSource<Encoded = AccessUnit>> {
    paired_using(marker, move |owner| {
        TcpPair::with_timeout(&owner.workspace_token(), owner.generation, timeout)
    })
}

fn paired_using(
    marker: u8,
    connect: impl FnOnce(&host::Attachment) -> TcpPair,
) -> Pair<impl WindowSource<Encoded = AccessUnit>> {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let mut grants = host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    grants.peripherals.extend([
        host::PeripheralClass::Playback,
        host::PeripheralClass::Microphone,
    ]);
    grants.clipboard_read = true;
    grants.clipboard_write = true;
    host.grant("device", grants).unwrap();
    let (mut feed, _) = input::open(&calls, &mut host, &owner, marker);
    let (mut client, stamp) = attach(&owner);
    let mut tls = connect(&owner);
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
    let mut sender = senders.pop().unwrap();
    advance(&mut host, &mut feed);
    let packets = send(&mut host, &owner, &mut feed, &mut sender, 1500);
    let pic = receive(&Loopback::new(), &mut video, &client, key, &packets, 1);
    video
        .present(&mut client, pic, |_, f| f.data()[512] == marker)
        .unwrap();
    let member = host.open_channels(&owner, tls.server).unwrap();
    let channels = Channels::new(tls.client, &client, stamp).unwrap();
    Pair {
        calls,
        host,
        owner,
        member,
        feed,
        sender,
        client,
        channels,
        video,
        key,
        picture: 1,
    }
}

impl<S: WindowSource<Encoded = AccessUnit>> Pair<S> {
    fn request(&mut self, service: Service) {
        match service {
            Service::Playback => self
                .channels
                .begin_audio(&mut self.client, Playback)
                .unwrap(),
            Service::Microphone => self
                .channels
                .begin_audio(&mut self.client, Microphone)
                .unwrap(),
            Service::Clipboard => self
                .channels
                .begin_clipboard(
                    &mut self.client,
                    Access {
                        read: true,
                        write: true,
                        ..Default::default()
                    },
                    rev(1),
                )
                .unwrap(),
            Service::Input => self
                .channels
                .begin_input(&mut self.client, self.key)
                .unwrap(),
            Service::WebAuthn => self.channels.begin_webauthn(&mut self.client).unwrap(),
        }
    }

    fn server(&mut self) -> Event {
        self.host
            .serve_channels(
                &mut self.member,
                Some((&mut self.sender, &mut self.feed)),
                Some(rev(1)),
                true,
            )
            .unwrap()
            .unwrap()
    }

    fn device(&mut self) -> Event {
        self.channels
            .receive(
                &mut self.client,
                None,
                |_, _| panic!("unexpected clipboard write"),
                true,
            )
            .unwrap()
            .unwrap()
    }

    fn bind(&mut self, service: Service) -> (Route, Route) {
        self.request(service);
        self.finish_bind(service)
    }

    fn bind_interleaved(&mut self) -> (Route, Route) {
        self.channels
            .begin_interleaved_clipboard(
                &mut self.client,
                Access {
                    read: true,
                    write: true,
                    ..Default::default()
                },
                rev(1),
            )
            .unwrap();
        let routes = self.finish_bind(Service::Clipboard);
        assert!(routes.0.interleaved() && routes.1.interleaved());
        routes
    }

    fn finish_bind(&mut self, service: Service) -> (Route, Route) {
        let Event::Bound(host) = self.server() else {
            panic!("host refused {service:?}")
        };
        let Event::Bound(client) = self.device() else {
            panic!("device refused {service:?}")
        };
        assert_eq!(host.service(), service);
        assert_eq!(client.service(), service);
        assert!(host != client);
        (host, client)
    }

    fn key_down(&mut self, route: &Route) {
        let id = self.client.queue_key(4, true).unwrap();
        self.channels.dispatch(&mut self.client, route, id).unwrap();
        assert!(matches!(self.server(), Event::Received(r) if r.service() == Service::Input));
        assert_eq!(self.client.held_inputs().len(), 1);
    }

    fn button_down(&mut self, route: &Route) {
        let id = self
            .client
            .queue_pointer(self.key, input::VIEW, 320., 240., PointerAction::Down(1))
            .unwrap();
        self.channels.dispatch(&mut self.client, route, id).unwrap();
        assert!(matches!(self.server(), Event::Received(r) if r.service() == Service::Input));
        assert_eq!(self.client.held_inputs().len(), 1);
    }

    fn marker(&mut self) -> [u8; 5] {
        self.picture += 1;
        advance(&mut self.host, &mut self.feed);
        let packets = send(
            &mut self.host,
            &self.owner,
            &mut self.feed,
            &mut self.sender,
            1500 * self.picture,
        );
        let pic = receive(
            &Loopback::new(),
            &mut self.video,
            &self.client,
            self.key,
            &packets,
            self.picture.into(),
        );
        let mut marker = [0; 5];
        self.video
            .present(&mut self.client, pic, |_, f| {
                marker.copy_from_slice(&f.data()[FRAME_LEN - 5..FRAME_LEN]);
                true
            })
            .unwrap();
        marker
    }

    fn speak(&mut self, route: &Route) {
        self.channels
            .microphone(&mut self.client, route, || {
                Block::new(Microphone, &[-312; 240])
            })
            .unwrap();
        assert!(matches!(self.server(), Event::Received(r) if r.service()==Service::Microphone));
    }
}

fn poll_upload<S: WindowSource<Encoded = AccessUnit>>(
    host: &mut TestHost,
    member: &mut Member,
    sender: &mut Sender,
    feed: &mut Feed<S>,
) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while member.transport().receive_deadline().is_none() {
        assert!(std::time::Instant::now() < until);
        assert!(
            host.serve_channels(member, Some((sender, feed)), Some(rev(1)), false)
                .unwrap()
                .is_none()
        );
        std::thread::yield_now();
    }
}

#[test]
fn privacy_or_audio_loss_discards_incomplete_image_before_publication() {
    use std::sync::atomic::Ordering::SeqCst;
    for privacy_lost in [true, false] {
        let mut p = paired();
        let (_, copy) = p.bind(Service::Clipboard);
        p.bind(Service::Playback);
        let (_, keys) = p.bind(Service::Input);
        p.key_down(&keys);
        let id = p.member.transport().connection_id();
        std::thread::scope(|scope| {
            let upload = scope.spawn(|| {
                p.channels
                    .copy(&mut p.client, &copy, rev(2), Format::Image, |_, _| {
                        Ok(image())
                    })
            });
            poll_upload(&mut p.host, &mut p.member, &mut p.sender, &mut p.feed);
            if privacy_lost {
                p.calls.board.lock().unwrap().lost = true;
            } else {
                p.calls.audio.lost.store(true, SeqCst);
            }
            assert_eq!(
                p.host.sync_channels(&mut p.member),
                Err(ChannelError::Unavailable)
            );
            assert!(id.upgrade().is_none());
            assert!(p.member.transport().receive_deadline().is_none());
            // The socket might have buffered the entire upload before close.
            // Only the receiving worker's clipboard revision proves delivery.
            let _ = upload.join().unwrap();
        });
        assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));
        assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Blocked);
        assert!(p.host.owned_session().is_some());
        assert_eq!(p.calls.media.reaped.load(SeqCst), 1);
        assert!(
            p.channels
                .receive(&mut p.client, None, |_, _| panic!(), true)
                .is_err()
        );
        assert!(p.client.held_inputs().is_empty());
        assert!(p.client.snapshot().is_none());
    }
}

#[test]
fn partial_image_allows_idle_input_release_and_preserves_a_new_local_copy() {
    let mut p = paired_with(input::IDLE_SHIFT);
    let (board, copy) = p.bind(Service::Clipboard);
    let (_, mic) = p.bind(Service::Microphone);
    let (_, keys) = p.bind(Service::Input);
    p.key_down(&keys);
    assert_eq!(p.marker(), [1, 0, 1, 0, 0]);
    std::thread::scope(|scope| {
        let upload = scope.spawn(|| {
            p.channels
                .copy(&mut p.client, &copy, rev(2), Format::Image, |_, _| {
                    Ok(image())
                })
        });
        poll_upload(&mut p.host, &mut p.member, &mut p.sender, &mut p.feed);
        // A large image takes several polls even if the entire encrypted
        // frame has arrived. The original input lease must be released now.
        p.host.sync_channels(&mut p.member).unwrap();
        assert!(p.member.transport().route(Service::Input).is_none());
        let newer = p
            .calls
            .board
            .lock()
            .unwrap()
            .put(Item::Text("new copy".into()));
        assert_eq!(newer, rev(2));
        let event = p
            .host
            .serve_channels(
                &mut p.member,
                Some((&mut p.sender, &mut p.feed)),
                Some(newer),
                true,
            )
            .unwrap();
        assert!(matches!(event, Some(Event::Stopped(r)) if r == board));
        upload.join().unwrap().unwrap();
        assert!(p.member.transport().receive_deadline().is_none());
    });
    assert!(matches!(p.device(), Event::Stopped(r) if r == keys));
    assert!(matches!(p.device(), Event::Stopped(r) if r == copy));
    assert!(p.client.held_inputs().is_empty());
    assert_eq!(p.marker(), [1, 0, 0, 0, 1]);
    assert_eq!(p.calls.board.lock().unwrap().put(image()), rev(3));
    p.speak(&mic);
}

fn expire_partial(deadline: Option<std::time::Instant>) {
    let remaining = deadline
        .unwrap()
        .saturating_duration_since(std::time::Instant::now());
    std::thread::sleep(remaining + std::time::Duration::from_millis(10));
}

#[test]
fn overdue_upload_fences_worker_reads_even_without_a_receive_tick() {
    use std::sync::atomic::Ordering::SeqCst;
    for playback in [true, false] {
        let mut p = paired_timeout(127, std::time::Duration::from_millis(500));
        let (board, copy) = p.bind(Service::Clipboard);
        let (speaker, _) = p.bind(Service::Playback);
        let (_, keys) = p.bind(Service::Input);
        p.key_down(&keys);
        let id = p.member.transport().connection_id();
        std::thread::scope(|scope| {
            let upload = scope.spawn(|| {
                p.channels
                    .copy(&mut p.client, &copy, rev(2), Format::Image, |_, _| {
                        Ok(image())
                    })
            });
            poll_upload(&mut p.host, &mut p.member, &mut p.sender, &mut p.feed);
            expire_partial(p.member.transport().receive_deadline());
            if playback {
                assert!(p.host.send_playback(&mut p.member, &speaker).is_err());
            } else {
                let current = p
                    .calls
                    .board
                    .lock()
                    .unwrap()
                    .put(Item::Text("new copy".into()));
                assert!(
                    p.host
                        .send_clipboard(&mut p.member, &board, current, Format::Text)
                        .is_err()
                );
            }
            let _ = upload.join().unwrap();
        });
        assert!(id.upgrade().is_none());
        assert_eq!(p.calls.audio.reads.load(SeqCst), 0);
        assert_eq!(p.calls.board.lock().unwrap().reads, 0);
        assert!(
            p.channels
                .receive(&mut p.client, None, |_, _| panic!(), true)
                .is_err()
        );
        assert!(p.client.held_inputs().is_empty());
    }
}

#[test]
fn overdue_download_fences_mic_and_copy_before_invoking_the_device() {
    use std::time::{Duration, Instant};
    for capture in [true, false] {
        let mut p = paired_timeout(127, Duration::from_millis(500));
        let (board, copy) = p.bind(Service::Clipboard);
        let (_, mic) = p.bind(Service::Microphone);
        let (_, keys) = p.bind(Service::Input);
        p.key_down(&keys);
        let id = p.channels.transport().connection_id();
        let current = p.calls.board.lock().unwrap().put(image());
        std::thread::scope(|scope| {
            let receiver = scope.spawn(|| {
                let until = Instant::now() + Duration::from_secs(5);
                while p.channels.transport().receive_deadline().is_none() {
                    assert!(Instant::now() < until);
                    assert!(
                        p.channels
                            .receive(&mut p.client, Some(rev(1)), |_, _| panic!(), false)
                            .unwrap()
                            .is_none()
                    );
                    std::thread::yield_now();
                }
                expire_partial(p.channels.transport().receive_deadline());
                if capture {
                    assert!(
                        p.channels
                            .microphone(&mut p.client, &mic, || panic!("late recording"))
                            .is_err()
                    );
                } else {
                    assert!(
                        p.channels
                            .copy(&mut p.client, &copy, rev(2), Format::Text, |_, _| panic!(
                                "late copy"
                            ))
                            .is_err()
                    );
                }
            });
            let _ = p
                .host
                .send_clipboard(&mut p.member, &board, current, Format::Image);
            receiver.join().unwrap();
        });
        assert!(id.upgrade().is_none());
        assert!(p.client.held_inputs().is_empty());
        assert!(p.client.snapshot().is_none());
    }
}

#[test]
fn partial_download_requires_uninterrupted_destination_and_honors_playback_stop() {
    for (first, middle, should_apply) in [
        (Some(rev(1)), Some(rev(1)), true),
        (Some(rev(1)), Some(rev(2)), false),
        (Some(rev(1)), None, false),
        (None, Some(rev(1)), false),
    ] {
        let mut p = paired();
        let (board, copy) = p.bind(Service::Clipboard);
        let (speaker, play) = p.bind(Service::Playback);
        let current = p.calls.board.lock().unwrap().put(image());
        std::thread::scope(|scope| {
            let receiver = scope.spawn(|| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while p.channels.transport().receive_deadline().is_none() {
                    assert!(std::time::Instant::now() < until);
                    assert!(
                        p.channels
                            .receive(&mut p.client, first, |_, _| panic!(), false)
                            .unwrap()
                            .is_none()
                    );
                    std::thread::yield_now();
                }
                let deadline = p.channels.transport().receive_deadline();
                p.channels.stop(&mut p.client, &play).unwrap();
                assert!(
                    p.channels
                        .receive(&mut p.client, middle, |_, _| panic!(), false)
                        .unwrap()
                        .is_none()
                );
                assert_eq!(deadline, p.channels.transport().receive_deadline());
                let mut applied = false;
                let event = p
                    .channels
                    .receive(
                        &mut p.client,
                        Some(rev(1)),
                        |expected, item| {
                            assert!(should_apply);
                            assert_eq!(expected, rev(1));
                            assert_eq!(item, image());
                            applied = true;
                            Ok(rev(2))
                        },
                        true,
                    )
                    .unwrap();
                assert_eq!(applied, should_apply);
                match event {
                    Some(Event::Received(route)) if should_apply => assert!(route == copy),
                    Some(Event::Stopped(route)) if !should_apply => assert!(route == copy),
                    _ => panic!("unexpected clipboard delivery"),
                }
                assert!(p.channels.transport().receive_deadline().is_none());
            });
            p.host
                .send_clipboard(&mut p.member, &board, current, Format::Image)
                .unwrap();
            receiver.join().unwrap();
        });
        assert!(matches!(p.server(), Event::Stopped(r) if r == speaker));
        if !should_apply {
            assert!(matches!(p.server(), Event::Stopped(r) if r == board));
        }
    }
}

#[test]
fn one_connection_routes_both_audio_directions_clipboard_and_held_input() {
    let mut p = paired();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    let (board, copy) = p.bind(Service::Clipboard);
    let (keyboard, keys) = p.bind(Service::Input);
    assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
    assert!(matches!(p.device(), Event::Received(r) if r == play));
    p.channels
        .play(&p.client, &play, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();
    p.speak(&mic);
    p.channels
        .copy(&mut p.client, &copy, rev(2), Format::Text, |_, _| {
            Ok(Item::Text("synthetic upload".into()))
        })
        .unwrap();
    assert!(matches!(p.server(), Event::Received(r) if r == board));
    let revision = p
        .calls
        .board
        .lock()
        .unwrap()
        .put(Item::Text("synthetic download".into()));
    assert_eq!(revision, rev(3));
    p.host
        .send_clipboard(&mut p.member, &board, revision, Format::Text)
        .unwrap();
    let pasted = p
        .channels
        .receive(
            &mut p.client,
            Some(rev(2)),
            |expected, item| {
                assert_eq!(expected, rev(2));
                assert_eq!(item, Item::Text("synthetic download".into()));
                Ok(rev(3))
            },
            true,
        )
        .unwrap();
    assert!(matches!(pasted, Some(Event::Received(r)) if r == copy));
    p.key_down(&keys);
    assert_eq!(p.marker(), [1, 0, 1, 0, 0]);
    let queued = p.client.queue_key(4, false).unwrap();
    p.host.stop_channel(&mut p.member, &keyboard).unwrap();
    assert!(matches!(p.device(), Event::Stopped(r) if r == keys));
    assert!(p.client.held_inputs().is_empty());
    assert_eq!(p.client.queued_len(), 0);
    assert!(p.channels.dispatch(&mut p.client, &keys, queued).is_err());
    assert_eq!(p.marker(), [1, 0, 0, 0, 1]);
    p.speak(&mic);
}

#[test]
fn local_release_and_crossed_stops_cannot_retire_a_new_route() {
    let mut p = paired();
    let (old_host, old_client) = p.bind(Service::Input);
    p.key_down(&old_client);
    p.client.emergency_release();
    p.channels.sync(&mut p.client).unwrap();
    assert!(matches!(p.server(), Event::Stopped(r) if r == old_host));
    assert_eq!(p.marker(), [1, 0, 0, 0, 1]);
    let (host, client) = p.bind(Service::Input);
    assert!(old_host != host && old_client != client);
    assert_eq!(
        p.host.stop_channel(&mut p.member, &old_host),
        Err(ChannelError::Stale)
    );
    assert_eq!(
        p.channels.stop(&mut p.client, &old_client),
        Err(ChannelError::Stale)
    );
    p.key_down(&client);
    p.channels.stop(&mut p.client, &client).unwrap();
    p.host.stop_channel(&mut p.member, &host).unwrap();
    assert!(matches!(p.server(), Event::Superseded));
    assert!(matches!(p.device(), Event::Superseded));
    assert_eq!(p.marker(), [2, 0, 0, 0, 2]);
    let (_, renewed) = p.bind(Service::Input);
    p.key_down(&renewed);
    assert_eq!(p.marker(), [3, 0, 1, 0, 2]);
}

#[test]
fn crossed_audio_data_and_revocation_discard_buffered_playback_without_stopping_mic() {
    let mut p = paired();
    let (host, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    assert!(p.host.send_playback(&mut p.member, &host).unwrap());
    p.channels.stop(&mut p.client, &play).unwrap();
    assert!(matches!(p.device(), Event::Superseded));
    assert!(matches!(p.server(), Event::Stopped(r) if r == host));
    let (host2, play2) = p.bind(Service::Playback);
    assert!(p.host.send_playback(&mut p.member, &host).is_err());
    assert!(p.host.send_playback(&mut p.member, &host2).unwrap());
    assert!(matches!(p.device(),Event::Received(r) if r == play2));
    let mut grant = p
        .host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    grant.peripherals.remove(&host::PeripheralClass::Playback);
    p.host.grant("device", grant).unwrap();
    p.host.sync_channels(&mut p.member).unwrap();
    assert!(matches!(p.device(),Event::Stopped(r) if r == play2));
    assert!(
        p.channels
            .play(&p.client, &play2, |_| panic!("retired sound"))
            .is_err()
    );
    p.request(Service::Playback);
    assert!(matches!(p.server(), Event::Refused(Service::Playback)));
    assert!(matches!(p.device(), Event::Refused(Service::Playback)));
    p.speak(&mic);
}

#[test]
fn cancelled_clipboard_reply_and_changed_destination_never_share_contents() {
    let mut p = paired();
    p.request(Service::Clipboard);
    let Event::Bound(route) = p.server() else {
        panic!()
    };
    p.client.stop_clipboard();
    assert!(matches!(p.device(), Event::Stopped(_)));
    assert!(matches!(p.server(), Event::Stopped(r) if r == route));
    let (board, copy) = p.bind(Service::Clipboard);
    let revision = p
        .calls
        .board
        .lock()
        .unwrap()
        .put(Item::Text("changed".into()));
    p.host
        .send_clipboard(&mut p.member, &board, revision, Format::Text)
        .unwrap();
    // The local clipboard has become unavailable. No destination means no write.
    assert!(matches!(p.device(), Event::Stopped(r) if r == copy));
    assert!(matches!(p.server(), Event::Stopped(r) if r == board));
    assert!(
        p.channels
            .copy(&mut p.client, &copy, rev(3), Format::Text, |_, _| panic!(
                "late clipboard read"
            ))
            .is_err()
    );
    p.bind(Service::Clipboard);
}

#[test]
fn closed_socket_detaches_the_owner_and_releases_the_worker_without_signout() {
    let mut p = paired();
    let (_, keys) = p.bind(Service::Input);
    p.key_down(&keys);
    assert!(
        p.channels
            .receive(&mut p.client, None, |_, _| panic!(), false)
            .unwrap()
            .is_none()
    );
    p.host.close_channels(&mut p.member).unwrap();
    assert!(
        p.channels
            .receive(&mut p.client, None, |_, _| panic!(), true)
            .is_err()
    );
    assert!(p.client.held_inputs().is_empty());
    assert!(p.client.snapshot().is_none());
    assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Detached);
    assert!(p.host.owned_session().is_some());
}

#[test]
fn dirty_input_queue_during_bind_is_released_and_a_fresh_attempt_can_start() {
    let mut p = paired();
    p.request(Service::Input);
    let Event::Bound(old) = p.server() else {
        panic!()
    };
    let stale = p.client.queue_key(4, true).unwrap();
    assert!(matches!(p.device(), Event::Stopped(_)));
    assert!(matches!(p.server(), Event::Stopped(r) if r == old));
    assert_eq!(p.client.queued_len(), 0);
    assert!(p.client.held_inputs().is_empty());
    assert_eq!(p.marker(), [0, 0, 0, 0, 1]);
    let (_, keys) = p.bind(Service::Input);
    assert!(p.channels.dispatch(&mut p.client, &keys, stale).is_err());
    p.key_down(&keys);
    assert_eq!(p.marker(), [1, 0, 1, 0, 1]);
}

#[test]
fn unrelated_stops_and_audio_are_dispatched_while_a_reply_is_pending() {
    let mut p = paired();
    let (audio, sound) = p.bind(Service::Playback);
    let (input, keys) = p.bind(Service::Input);
    p.key_down(&keys);
    p.request(Service::Microphone);
    assert!(p.channels.begin_input(&mut p.client, p.key).is_err());
    assert!(p.host.send_playback(&mut p.member, &audio).unwrap());
    p.host.stop_channel(&mut p.member, &input).unwrap();
    assert!(matches!(p.server(), Event::Bound(r) if r.service()==Service::Microphone));
    assert!(matches!(p.device(), Event::Received(r) if r == sound));
    assert!(matches!(p.device(), Event::Stopped(r) if r == keys));
    assert!(p.client.held_inputs().is_empty());
    let Event::Bound(mic) = p.device() else {
        panic!()
    };
    p.speak(&mic);
    assert_eq!(p.marker(), [1, 0, 0, 0, 1]);
}

#[test]
fn failed_shared_socket_during_negotiation_clears_held_input_and_pending_consent() {
    let mut p = paired();
    let (_, keys) = p.bind(Service::Input);
    p.key_down(&keys);
    p.request(Service::Clipboard);
    p.channels.transport().close();
    assert_eq!(
        p.channels.sync(&mut p.client),
        Err(ChannelError::Unavailable)
    );
    assert!(p.client.held_inputs().is_empty());
    assert!(p.client.snapshot().is_none());
    // Depending on TCP buffering the host can read the complete last request
    // before observing EOF. Neither path should keep a controller attached.
    for _ in 0..2 {
        if p.host
            .serve_channels(
                &mut p.member,
                Some((&mut p.sender, &mut p.feed)),
                None,
                true,
            )
            .is_err()
        {
            break;
        }
    }
    assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Detached);
    assert!(p.host.owned_session().is_some());
}

#[test]
fn idle_device_or_privacy_loss_fences_every_channel_before_another_packet() {
    use std::sync::atomic::Ordering::SeqCst;
    for lost in ["playback port", "changed audio lease", "clipboard privacy"] {
        let mut p = paired();
        let (speaker, play) = p.bind(Service::Playback);
        let (_, mic) = p.bind(Service::Microphone);
        let (_, clip) = p.bind(Service::Clipboard);
        let (_, keys) = p.bind(Service::Input);
        p.key_down(&keys);
        assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
        assert!(matches!(p.device(), Event::Received(_)));
        p.host.sync_channels(&mut p.member).unwrap();
        match lost {
            "playback port" => p.calls.audio.lost.store(true, SeqCst),
            "changed audio lease" => p.calls.audio.replaced.store(true, SeqCst),
            _ => p.calls.board.lock().unwrap().lost = true,
        }
        let id = p.member.transport().connection_id();
        assert_eq!(
            p.host.sync_channels(&mut p.member),
            Err(ChannelError::Unavailable),
            "{lost}"
        );
        assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Blocked);
        assert!(id.upgrade().is_none());
        assert!(p.host.owned_session().is_some());
        assert!(
            p.channels
                .receive(&mut p.client, None, |_, _| panic!(), true)
                .is_err()
        );
        assert!(p.client.held_inputs().is_empty());
        assert!(p.client.snapshot().is_none());
        assert!(
            p.channels
                .play(&p.client, &play, |_| panic!("late playback"))
                .is_err()
        );
        assert!(
            p.channels
                .microphone(&mut p.client, &mic, || panic!("late capture"))
                .is_err()
        );
        assert!(
            p.channels
                .copy(&mut p.client, &clip, rev(2), Format::Text, |_, _| panic!(
                    "late clipboard read"
                ))
                .is_err()
        );
    }
}

#[test]
fn sync_distinguishes_a_foreign_controller_from_local_disconnect() {
    let mut p = paired();
    let (_, keys) = p.bind(Service::Input);
    let id = p.channels.transport().connection_id();
    let (mut foreign, _) = attach(&p.owner);
    assert_eq!(p.channels.sync(&mut foreign), Err(ChannelError::Stale));
    assert!(id.upgrade().is_some());
    p.key_down(&keys);
    p.client.disconnect();
    assert_eq!(p.channels.sync(&mut p.client), Err(ChannelError::Stale));
    assert!(id.upgrade().is_none());
    assert!(
        p.host
            .serve_channels(
                &mut p.member,
                Some((&mut p.sender, &mut p.feed)),
                None,
                true
            )
            .is_err()
    );
    assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Detached);
    assert!(p.host.owned_session().is_some());
}

#[test]
fn idle_focus_or_capture_loss_stops_only_input_and_allows_rebind() {
    use std::sync::atomic::Ordering::SeqCst;

    for pointer in [false, true] {
        let mut p = paired_with(input::IDLE_SHIFT);
        let (speaker, play) = p.bind(Service::Playback);
        let (_, mic) = p.bind(Service::Microphone);
        let (keyboard, keys) = p.bind(Service::Input);
        if pointer {
            p.button_down(&keys);
        } else {
            p.key_down(&keys);
        }
        // Before focus or capture shifts, an idle sync keeps the route live.
        p.host.sync_channels(&mut p.member).unwrap();
        assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
        assert!(matches!(p.device(), Event::Received(r) if r == play));
        p.channels
            .play(&p.client, &play, |samples| {
                assert_eq!(samples, &[543; 480]);
                Ok(())
            })
            .unwrap();

        // Capturing the next picture while input is held flips second_control
        // in the worker while leaving the app root unchanged.
        let held = if pointer {
            [0, 1, 0, 1, 0]
        } else {
            [1, 0, 1, 0, 0]
        };
        assert_eq!(p.marker(), held);

        // Queue a follow-up event locally without sending any further input.
        let queued = if pointer {
            p.client
                .queue_pointer(p.key, input::VIEW, 320., 240., PointerAction::Up(1))
                .unwrap()
        } else {
            p.client.queue_key(4, false).unwrap()
        };
        assert_eq!(p.client.queued_len(), 1);
        assert_eq!(p.client.held_inputs().len(), 1);

        // Host idle sync queries the worker, stops only the lost input route,
        // and leaves unrelated audio and video channels live.
        p.host.sync_channels(&mut p.member).unwrap();
        assert!(matches!(p.device(), Event::Stopped(r) if r == keys));
        assert!(p.client.held_inputs().is_empty());
        assert_eq!(p.client.queued_len(), 0);
        assert!(p.channels.dispatch(&mut p.client, &keys, queued).is_err());
        assert_eq!(
            p.host.stop_channel(&mut p.member, &keyboard),
            Err(ChannelError::Stale)
        );
        assert_eq!(
            p.channels.stop(&mut p.client, &keys),
            Err(ChannelError::Stale)
        );

        let released = if pointer {
            [0, 1, 0, 0, 1]
        } else {
            [1, 0, 0, 0, 1]
        };
        assert_eq!(p.marker(), released);
        assert_eq!(p.calls.media.reaped.load(SeqCst), 0);
        assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Active);

        assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
        assert!(matches!(p.device(), Event::Received(r) if r == play));
        p.channels
            .play(&p.client, &play, |samples| {
                assert_eq!(samples, &[543; 480]);
                Ok(())
            })
            .unwrap();
        p.speak(&mic);

        let (fresh_host, fresh_client) = p.bind(Service::Input);
        assert!(fresh_host != keyboard && fresh_client != keys);
        assert!(
            p.channels
                .dispatch(&mut p.client, &fresh_client, queued)
                .is_err()
        );
        assert_eq!(
            p.host.stop_channel(&mut p.member, &keyboard),
            Err(ChannelError::Stale)
        );
        assert_eq!(
            p.channels.stop(&mut p.client, &keys),
            Err(ChannelError::Stale)
        );
        if pointer {
            p.button_down(&fresh_client);
        } else {
            p.key_down(&fresh_client);
        }
        p.host.sync_channels(&mut p.member).unwrap();
        let rebound = if pointer {
            [0, 2, 0, 1, 1]
        } else {
            [2, 0, 1, 0, 1]
        };
        assert_eq!(p.marker(), rebound);
        p.host.sync_channels(&mut p.member).unwrap();
        assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
        assert!(matches!(p.device(), Event::Received(r) if r == play));
    }
}

#[test]
fn idle_socket_poll_observes_release_without_another_input_record() {
    use std::{
        sync::atomic::Ordering::SeqCst,
        time::{Duration, Instant},
    };

    for lose_reply in [false, true] {
        let mut p = paired_with(input::IDLE_SHIFT);
        let (_, keys) = p.bind(Service::Input);
        p.key_down(&keys);
        assert_eq!(p.marker(), [1, 0, 1, 0, 0]);
        p.calls.media.lose_input_reply.store(lose_reply, SeqCst);
        let deadline = Instant::now() + Duration::from_secs(3);
        // Drive the normal nonblocking loop without a local notification
        // or an incoming packet. The host must initiate the status query.
        loop {
            let tick = p.host.serve_channels(
                &mut p.member,
                Some((&mut p.sender, &mut p.feed)),
                None,
                false,
            );
            if let Err(error) = tick {
                assert!(lose_reply);
                assert_eq!(error, ChannelError::Unavailable);
                assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Blocked);
                assert!(!p.calls.media.lose_input_reply.load(SeqCst));
                assert!(
                    p.channels
                        .receive(&mut p.client, None, |_, _| panic!(), true)
                        .is_err()
                );
                assert!(p.client.snapshot().is_none());
                break;
            }
            assert!(matches!(tick, Ok(None)));
            if let Some(event) = p
                .channels
                .receive(&mut p.client, None, |_, _| panic!(), false)
                .unwrap()
            {
                assert!(!lose_reply);
                assert!(matches!(event, Event::Stopped(route) if route == keys));
                assert_eq!(p.marker(), [1, 0, 0, 0, 1]);
                break;
            }
            assert!(Instant::now() < deadline, "idle input still held");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(p.client.held_inputs().is_empty());
        assert!(p.host.owned_session().is_some());
    }
}

#[test]
fn worker_releases_a_lost_input_endpoint_before_the_host_polls() {
    use std::time::{Duration, Instant};
    for pointer in [true, false] {
        let mut p = paired_with(input::IDLE_ENDPOINT_LOSS);
        let (_, mic) = p.bind(Service::Microphone);
        let (_, keys) = p.bind(Service::Input);
        if pointer {
            p.button_down(&keys);
        } else {
            p.key_down(&keys);
        }
        // The worker still sees the same focused control. Only its local
        // endpoint has withdrawn. No further input or status request is sent.
        let until = Instant::now() + Duration::from_secs(2);
        let released = if pointer {
            [0, 1, 0, 0, 1]
        } else {
            [1, 0, 0, 0, 1]
        };
        while p.marker() != released {
            assert!(Instant::now() < until, "worker awaited a host input check");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.client.held_inputs().len(), 1);
        p.host.sync_channels(&mut p.member).unwrap();
        assert!(matches!(p.device(), Event::Stopped(route) if route == keys));
        assert!(p.client.held_inputs().is_empty());
        assert_eq!(p.marker(), released);
        p.speak(&mic);
    }
}

#[test]
fn idle_input_recheck_error_closes_member_and_blocks_host() {
    use std::sync::atomic::Ordering::SeqCst;

    for pointer in [false, true] {
        let mut p = paired_with(input::IDLE_RECHECK_ERROR);
        let (speaker, play) = p.bind(Service::Playback);
        let (_, mic) = p.bind(Service::Microphone);
        let (_, clip) = p.bind(Service::Clipboard);
        let (_, keys) = p.bind(Service::Input);
        assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
        assert!(matches!(p.device(), Event::Received(r) if r == play));
        p.channels
            .play(&p.client, &play, |samples| {
                assert_eq!(samples, &[543; 480]);
                Ok(())
            })
            .unwrap();
        // With nothing held, idle sync succeeds and keeps every route live.
        p.host.sync_channels(&mut p.member).unwrap();
        if pointer {
            p.button_down(&keys);
        } else {
            p.key_down(&keys);
        }
        let queued = if pointer {
            p.client
                .queue_pointer(p.key, input::VIEW, 320., 240., PointerAction::Up(1))
                .unwrap()
        } else {
            p.client.queue_key(4, false).unwrap()
        };
        assert_eq!(p.client.queued_len(), 1);
        let id = p.member.transport().connection_id();
        assert_eq!(
            p.host.sync_channels(&mut p.member),
            Err(ChannelError::Unavailable)
        );
        assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Blocked);
        assert!(id.upgrade().is_none());
        assert!(p.host.owned_session().is_some());
        assert_eq!(p.calls.media.reaped.load(SeqCst), 1);
        assert!(p.feed.run_due(&mut p.host).is_err());
        assert!(
            p.channels
                .receive(&mut p.client, None, |_, _| panic!(), true)
                .is_err()
        );
        assert!(p.client.held_inputs().is_empty());
        assert_eq!(p.client.queued_len(), 0);
        assert!(p.client.snapshot().is_none());
        assert!(p.channels.dispatch(&mut p.client, &keys, queued).is_err());
        assert!(
            p.channels
                .play(&p.client, &play, |_| panic!("late playback"))
                .is_err()
        );
        assert!(
            p.channels
                .microphone(&mut p.client, &mic, || panic!("late capture"))
                .is_err()
        );
        assert!(
            p.channels
                .copy(&mut p.client, &clip, rev(2), Format::Text, |_, _| panic!(
                    "late clipboard read"
                ))
                .is_err()
        );
    }
}
