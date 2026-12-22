//! Exercise opt-in interleaved Work clipboard fragmentation over the shared
//! TLS loopback connection alongside live audio and input traffic.

use super::*;
use nightjar_core::work_clipboard::Error as ClipboardError;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

fn wait_for<T>(label: &str, mut step: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + TIMEOUT;
    loop {
        assert!(Instant::now() < until, "timed out: {label}");
        if let Some(value) = step() {
            return value;
        }
        std::thread::yield_now();
    }
}

impl<S: WindowSource<Encoded = AccessUnit>> Pair<S> {
    fn tick_host(&mut self, expected: Option<Revision>) -> Option<Event> {
        let feed = Some((&mut self.sender, &mut self.feed));
        self.host
            .serve_channels(&mut self.member, feed, expected, false)
            .unwrap()
    }

    fn tick_client(
        &mut self,
        expected: Option<Revision>,
        apply: impl FnOnce(Revision, Item) -> Result<Revision, ClipboardError>,
    ) -> Option<Event> {
        self.channels
            .receive(&mut self.client, expected, apply, false)
            .unwrap()
    }

    fn host_event(&mut self, expected: Option<Revision>) -> Event {
        wait_for("host event", || self.tick_host(expected))
    }

    fn client_event(&mut self, expected: Option<Revision>) -> Event {
        wait_for("client event", || {
            self.tick_client(expected, |_, _| panic!("unexpected apply"))
        })
    }

    fn start_download(&mut self, board: &Route, destination: Revision) {
        let current = self.calls.board.lock().unwrap().put(image());
        self.host
            .queue_clipboard(&mut self.member, board, current, Format::Image)
            .unwrap();
        let deny = |_, _| panic!("early apply");
        assert!(!self.channels.transport().clipboard_pending());
        assert!(self.tick_client(Some(destination), deny).is_none());
        assert!(!self.channels.transport().clipboard_pending());
        assert!(!self.host.flush_clipboard(&mut self.member, board).unwrap());
        wait_for("first download fragment", || {
            assert!(self.tick_client(Some(destination), deny).is_none());
            self.channels.transport().clipboard_pending().then_some(())
        });
    }

    fn start_upload(&mut self, clip: &Route) {
        let mut reads = 0;
        let read = |ver, kind| {
            assert_eq!((ver, kind), (rev(2), Format::Image));
            reads += 1;
            Ok(image())
        };
        self.channels
            .queue_copy(&mut self.client, clip, rev(2), Format::Image, read)
            .unwrap();
        assert_eq!(reads, 1);
        assert!(!self.member.transport().clipboard_pending());
        assert!(self.tick_host(Some(rev(1))).is_none());
        assert!(!self.member.transport().clipboard_pending());
        let done = self
            .channels
            .flush_clipboard(&mut self.client, clip)
            .unwrap();
        assert!(!done);
        wait_for("first upload fragment", || {
            assert!(self.tick_host(Some(rev(1))).is_none());
            self.member.transport().clipboard_pending().then_some(())
        });
    }

    fn finish_download(
        &mut self,
        board: &Route,
        expected: Option<Revision>,
        mut apply: impl FnMut(Revision, Item) -> Result<Revision, ClipboardError>,
    ) -> (Event, bool) {
        let mut flushed = false;
        let event = wait_for("finish download", || {
            if !flushed {
                flushed = self.host.flush_clipboard(&mut self.member, board).unwrap();
            }
            self.tick_client(expected, &mut apply)
        });
        (event, flushed)
    }

    fn finish_upload(&mut self, clip: &Route, expected: Option<Revision>) -> (Event, bool) {
        let mut flushed = false;
        let event = wait_for("finish upload", || {
            if !flushed {
                flushed = self
                    .channels
                    .flush_clipboard(&mut self.client, clip)
                    .unwrap();
            }
            self.tick_host(expected)
        });
        (event, flushed)
    }

    fn deliver_playback(&mut self, speaker: &Route, play: &Route, expected: Option<Revision>) {
        assert!(self.host.send_playback(&mut self.member, speaker).unwrap());
        assert!(matches!(self.client_event(expected), Event::Received(r) if r == *play));
        self.channels
            .play(&self.client, play, |s| {
                assert_eq!(s, &[543; 480]);
                Ok(())
            })
            .unwrap();
    }

    fn assert_stale_clipboard(&mut self, board: &Route, clip: &Route) {
        let err = ChannelError::Stale;
        assert_eq!(self.host.stop_channel(&mut self.member, board), Err(err));
        assert_eq!(self.host.flush_clipboard(&mut self.member, board), Err(err));
        let q = self
            .host
            .queue_clipboard(&mut self.member, board, rev(9), Format::Image);
        assert_eq!(q, Err(err));
        assert_eq!(self.channels.stop(&mut self.client, clip), Err(err));
        assert_eq!(
            self.channels.flush_clipboard(&mut self.client, clip),
            Err(err)
        );
        let copy =
            self.channels
                .queue_copy(&mut self.client, clip, rev(9), Format::Image, |_, _| {
                    panic!("stale clipboard read")
                });
        assert_eq!(copy, Err(ClipboardError::Stale));
    }
}

#[test]
fn host_image_interleaves_with_playback_mic_and_input_and_applies_once() {
    let mut p = paired();
    let (board, clip) = p.bind_interleaved();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    let (_, keys) = p.bind(Service::Input);
    p.start_download(&board, rev(1));
    assert_eq!(p.calls.board.lock().unwrap().reads, 1);

    p.deliver_playback(&speaker, &play, Some(rev(1)));
    p.speak(&mic);
    p.key_down(&keys);
    assert_eq!(p.marker(), [1, 0, 1, 0, 0]);
    assert!(p.channels.transport().clipboard_pending());

    let mut applied = 0;
    let (event, flushed) = p.finish_download(&board, Some(rev(1)), |expected, item| {
        assert_eq!((expected, item), (rev(1), image()));
        applied += 1;
        Ok(rev(2))
    });
    assert!(flushed && applied == 1 && matches!(event, Event::Received(r) if r == clip));
    assert_eq!(p.calls.board.lock().unwrap().reads, 1);
    assert!(!p.channels.transport().clipboard_pending());
    assert!(
        p.tick_client(Some(rev(2)), |_, _| panic!("extra"))
            .is_none()
    );
}

#[test]
fn client_image_interleaves_with_mic_playback_and_input_and_applies_once() {
    let mut p = paired();
    let (board, clip) = p.bind_interleaved();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    let (_, keys) = p.bind(Service::Input);
    p.start_upload(&clip);
    assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));

    p.speak(&mic);
    p.key_down(&keys);
    assert_eq!(p.marker(), [1, 0, 1, 0, 0]);
    p.deliver_playback(&speaker, &play, Some(rev(1)));
    assert!(p.member.transport().clipboard_pending());
    assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));

    let (event, flushed) = p.finish_upload(&clip, Some(rev(1)));
    assert!(flushed && matches!(event, Event::Received(r) if r == board));
    assert!(!p.member.transport().clipboard_pending());
    assert_eq!(p.calls.board.lock().unwrap().current(), rev(2));
    assert!(p.tick_host(Some(rev(2))).is_none());
    assert_eq!(p.calls.board.lock().unwrap().current(), rev(2));
}

#[test]
fn mid_item_revision_change_across_audio_retires_clipboard_even_if_restored() {
    let mut p = paired();
    let (board, clip) = p.bind_interleaved();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    p.start_download(&board, rev(1));
    p.deliver_playback(&speaker, &play, Some(rev(2)));
    let (event, _) = p.finish_download(&board, Some(rev(1)), |_, _| panic!("changed dest"));
    assert!(matches!(event, Event::Stopped(r) if r == clip));
    assert!(!p.channels.transport().clipboard_pending());
    assert!(matches!(p.host_event(Some(rev(1))), Event::Stopped(r) if r == board));
    p.speak(&mic);

    let mut p = paired();
    let (board, clip) = p.bind_interleaved();
    let (mic_host, mic) = p.bind(Service::Microphone);
    p.start_upload(&clip);
    p.channels
        .microphone(&mut p.client, &mic, || Block::new(Microphone, &[-312; 240]))
        .unwrap();
    assert!(matches!(p.host_event(Some(rev(2))), Event::Received(r) if r == mic_host));
    let (event, _) = p.finish_upload(&clip, Some(rev(1)));
    assert!(matches!(event, Event::Stopped(r) if r == board));
    assert!(!p.member.transport().clipboard_pending());
    assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));
    assert!(matches!(p.client_event(Some(rev(1))), Event::Stopped(r) if r == clip));
    p.speak(&mic);
}

#[test]
fn explicit_stop_during_pending_image_retires_only_clipboard_and_allows_rebind() {
    for (upload, host_stops) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut p = paired();
        let (board, clip) = p.bind_interleaved();
        let (_, mic) = p.bind(Service::Microphone);
        if upload {
            p.start_upload(&clip);
        } else {
            p.start_download(&board, rev(1));
        }
        if host_stops {
            p.host.stop_channel(&mut p.member, &board).unwrap();
            assert!(!p.member.transport().clipboard_pending());
            assert!(matches!(p.client_event(Some(rev(1))), Event::Stopped(r) if r == clip));
        } else {
            p.channels.stop(&mut p.client, &clip).unwrap();
            assert!(!p.channels.transport().clipboard_pending());
            assert!(matches!(p.host_event(Some(rev(1))), Event::Stopped(r) if r == board));
        }
        assert!(!p.member.transport().clipboard_pending());
        assert!(!p.channels.transport().clipboard_pending());
        p.assert_stale_clipboard(&board, &clip);
        assert_eq!(p.calls.board.lock().unwrap().reads, usize::from(!upload));
        if upload {
            assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));
        }
        p.speak(&mic);

        let (board2, clip2) = p.bind_interleaved();
        assert!(board2 != board && clip2 != clip);
        p.assert_stale_clipboard(&board, &clip);
        if upload {
            p.start_upload(&clip2);
            let (event, flushed) = p.finish_upload(&clip2, Some(rev(1)));
            assert!(flushed && matches!(event, Event::Received(r) if r == board2));
            assert_eq!(p.calls.board.lock().unwrap().current(), rev(2));
            assert_eq!(p.calls.board.lock().unwrap().reads, 0);
        } else {
            p.start_download(&board2, rev(1));
            let mut applied = 0;
            let (event, flushed) = p.finish_download(&board2, Some(rev(1)), |expected, item| {
                assert_eq!((expected, item), (rev(1), image()));
                applied += 1;
                Ok(rev(2))
            });
            assert!(flushed && applied == 1 && matches!(event, Event::Received(r) if r == clip2));
            assert_eq!(p.calls.board.lock().unwrap().reads, 2);
        }
        p.speak(&mic);
    }
}

#[test]
fn a_local_replacement_before_the_locked_read_keeps_both_clipboard_modes_live() {
    for interleaved in [false, true] {
        let mut p = paired();
        let (board, copy) = if interleaved {
            p.bind_interleaved()
        } else {
            p.bind(Service::Clipboard)
        };
        let old = p.calls.board.lock().unwrap().put(Item::Text("old".into()));
        let new = p.calls.board.lock().unwrap().put(Item::Text("new".into()));
        let mut send = |revision| {
            if interleaved {
                p.host
                    .queue_clipboard(&mut p.member, &board, revision, Format::Text)
            } else {
                p.host
                    .send_clipboard(&mut p.member, &board, revision, Format::Text)
            }
        };
        assert_eq!(send(old), Err(ChannelError::Conflict));
        assert_eq!(p.calls.board.lock().unwrap().reads, 0);
        send(new).unwrap();
        if interleaved {
            wait_for("flush fresh text", || {
                p.host
                    .flush_clipboard(&mut p.member, &board)
                    .unwrap()
                    .then_some(())
            });
        }
        let event = wait_for("replacement", || {
            p.tick_client(Some(rev(1)), |expected, item| {
                assert_eq!(expected, rev(1));
                assert_eq!(item, Item::Text("new".into()));
                Ok(rev(2))
            })
        });
        assert!(matches!(event, Event::Received(r) if r == copy));
        assert_eq!(p.calls.board.lock().unwrap().reads, 1);
    }
}

#[test]
fn wrong_mode_or_busy_queue_does_not_read_another_selection() {
    let mut p = paired();
    let (board, clip) = p.bind(Service::Clipboard);
    let no_read = |_, _| panic!("should not read clipboard");
    assert_eq!(
        p.channels
            .queue_copy(&mut p.client, &clip, rev(2), Format::Image, no_read),
        Err(ClipboardError::Denied)
    );
    assert_eq!(
        p.host
            .queue_clipboard(&mut p.member, &board, rev(2), Format::Image),
        Err(ChannelError::Denied)
    );
    assert_eq!(p.calls.board.lock().unwrap().reads, 0);
    p.channels.stop(&mut p.client, &clip).unwrap();
    assert!(matches!(p.server(), Event::Stopped(r) if r == board));

    let (board, clip) = p.bind_interleaved();
    assert_eq!(
        p.channels
            .copy(&mut p.client, &clip, rev(2), Format::Image, no_read),
        Err(ClipboardError::Denied)
    );
    assert_eq!(
        p.host
            .send_clipboard(&mut p.member, &board, rev(2), Format::Image),
        Err(ChannelError::Denied)
    );
    p.start_upload(&clip);
    assert_eq!(
        p.channels
            .queue_copy(&mut p.client, &clip, rev(3), Format::Text, no_read),
        Err(ClipboardError::Conflict)
    );
    let (event, flushed) = p.finish_upload(&clip, Some(rev(1)));
    assert!(flushed && matches!(event, Event::Received(r) if r == board));
    // The upload advanced Nightjar’s local selection to revision two.
    p.start_download(&board, rev(2));
    assert_eq!(
        p.host
            .queue_clipboard(&mut p.member, &board, rev(4), Format::Text),
        Err(ChannelError::Conflict)
    );
    assert_eq!(p.calls.board.lock().unwrap().reads, 1);
    let (event, flushed) = p.finish_download(&board, Some(rev(2)), |expected, item| {
        assert_eq!(expected, rev(2));
        assert_eq!(item, image());
        Ok(rev(3))
    });
    assert!(flushed && matches!(event, Event::Received(r) if r == clip));
}

#[test]
fn withdrawal_between_pieces_discards_the_copy_and_keeps_mic_live() {
    let mut p = paired();
    let (board, clip) = p.bind_interleaved();
    let (_, mic) = p.bind(Service::Microphone);
    p.start_upload(&clip);
    p.client.stop_clipboard();
    assert!(p.channels.flush_clipboard(&mut p.client, &clip).is_err());
    assert!(matches!(p.host_event(Some(rev(1))), Event::Stopped(r) if r == board));
    assert!(!p.member.transport().clipboard_pending());
    assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));
    p.speak(&mic);

    let (board, clip) = p.bind_interleaved();
    p.start_download(&board, rev(1));
    let mut grants = p
        .host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    grants.clipboard_read = false;
    p.host.grant("device", grants).unwrap();
    assert!(p.host.flush_clipboard(&mut p.member, &board).is_err());
    assert!(matches!(p.client_event(Some(rev(1))), Event::Stopped(r) if r == clip));
    assert!(!p.channels.transport().clipboard_pending());
    assert_eq!(p.calls.board.lock().unwrap().reads, 1);
    p.speak(&mic);
}

#[test]
fn worker_privacy_loss_between_pieces_blocks_delivery_and_releases_input() {
    let mut p = paired();
    let (board, _) = p.bind_interleaved();
    let (_, keys) = p.bind(Service::Input);
    p.key_down(&keys);
    p.start_download(&board, rev(1));
    p.calls.board.lock().unwrap().lost = true;
    assert_eq!(
        p.host.flush_clipboard(&mut p.member, &board),
        Err(ChannelError::Unavailable)
    );
    assert_eq!(p.host.phase(), host::provider::CoordinatorPhase::Blocked);
    assert!(p.member.transport().connection_id().upgrade().is_none());
    assert!(
        p.channels
            .receive(
                &mut p.client,
                Some(rev(1)),
                |_, _| panic!("late paste"),
                true
            )
            .is_err()
    );
    assert!(!p.channels.transport().clipboard_pending());
    assert!(p.client.held_inputs().is_empty());
    assert!(p.client.snapshot().is_none());
}

#[test]
fn interleaving_does_not_extend_either_clipboard_deadline() {
    let mut p = paired_timeout(127, Duration::from_millis(500));
    let (board, _) = p.bind_interleaved();
    let (speaker, play) = p.bind(Service::Playback);
    p.start_download(&board, rev(1));
    let sender = p.member.transport().receive_deadline();
    let receiver = p.channels.transport().receive_deadline();
    p.deliver_playback(&speaker, &play, Some(rev(1)));
    assert!(!p.host.flush_clipboard(&mut p.member, &board).unwrap());
    p.deliver_playback(&speaker, &play, Some(rev(1)));
    assert_eq!(p.member.transport().receive_deadline(), sender);
    assert_eq!(p.channels.transport().receive_deadline(), receiver);
    expire_partial(Some(sender.unwrap().max(receiver.unwrap())));
    assert!(p.host.flush_clipboard(&mut p.member, &board).is_err());
    assert!(
        p.channels
            .receive(
                &mut p.client,
                Some(rev(1)),
                |_, _| panic!("late paste"),
                false
            )
            .is_err()
    );
    assert!(!p.channels.transport().clipboard_pending());
    assert!(p.client.snapshot().is_none());
}

#[test]
fn full_buffers_skip_audio_callbacks_and_resume_on_the_original_routes() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut p = paired_using(127, TcpPair::constrained);
    let (board, clip) = p.bind_interleaved();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);

    // Withhold all further reads until rustls has a partial write in flight.
    p.start_upload(&clip);
    while !p.channels.transport().clipboard_write_pending() {
        assert!(!p.channels.flush_clipboard(&mut p.client, &clip).unwrap());
    }
    assert_eq!(
        p.channels
            .microphone(&mut p.client, &mic, || panic!("stalled microphone")),
        Err(nightjar_core::work_audio::Error::Conflict)
    );
    assert_eq!(
        p.channels.begin_input(&mut p.client, p.key),
        Err(nightjar_core::work_input::Error::Conflict)
    );
    let (event, flushed) = p.finish_upload(&clip, Some(rev(1)));
    assert!(flushed && matches!(event, Event::Received(r) if r == board));
    assert!(!p.channels.transport().clipboard_write_pending());
    p.speak(&mic);

    p.start_download(&board, rev(2));
    while !p.member.transport().clipboard_write_pending() {
        assert!(!p.host.flush_clipboard(&mut p.member, &board).unwrap());
    }
    assert!(!p.host.send_playback(&mut p.member, &speaker).unwrap());
    assert_eq!(p.calls.audio.reads.load(SeqCst), 0);
    let (event, flushed) = p.finish_download(&board, Some(rev(2)), |expected, item| {
        assert_eq!((expected, item), (rev(2), image()));
        Ok(rev(3))
    });
    assert!(flushed && matches!(event, Event::Received(r) if r == clip));
    assert!(!p.member.transport().clipboard_write_pending());
    p.deliver_playback(&speaker, &play, Some(rev(3)));
    assert_eq!(p.calls.audio.reads.load(SeqCst), 1);
    let (_, keys) = p.bind(Service::Input);
    p.key_down(&keys);
}

#[test]
fn stopping_with_an_unfinished_tls_write_closes_instead_of_sending_after_withdrawal() {
    for upload in [true, false] {
        let mut p = paired_using(127, TcpPair::constrained);
        let (board, clip) = p.bind_interleaved();
        let (_, keys) = p.bind(Service::Input);
        p.key_down(&keys);
        if upload {
            p.start_upload(&clip);
            while !p.channels.transport().clipboard_write_pending() {
                assert!(!p.channels.flush_clipboard(&mut p.client, &clip).unwrap());
            }
            assert_eq!(
                p.channels.stop(&mut p.client, &clip),
                Err(ChannelError::Unavailable)
            );
            assert!(p.channels.transport().connection_id().upgrade().is_none());
            assert!(
                p.host
                    .serve_channels(
                        &mut p.member,
                        Some((&mut p.sender, &mut p.feed)),
                        Some(rev(1)),
                        true
                    )
                    .is_err()
            );
            assert_eq!(p.calls.board.lock().unwrap().current(), rev(1));
        } else {
            p.start_download(&board, rev(1));
            while !p.member.transport().clipboard_write_pending() {
                assert!(!p.host.flush_clipboard(&mut p.member, &board).unwrap());
            }
            assert_eq!(
                p.host.stop_channel(&mut p.member, &board),
                Err(ChannelError::Unavailable)
            );
            assert!(p.member.transport().connection_id().upgrade().is_none());
            assert!(
                p.channels
                    .receive(
                        &mut p.client,
                        Some(rev(1)),
                        |_, _| panic!("late paste"),
                        true
                    )
                    .is_err()
            );
        }
        assert!(p.channels.transport().connection_id().upgrade().is_none());
        assert!(p.member.transport().connection_id().upgrade().is_none());
        assert!(!p.member.transport().clipboard_pending());
        assert!(!p.channels.transport().clipboard_pending());
        assert!(p.client.held_inputs().is_empty());
        assert!(p.client.snapshot().is_none());
        assert!(p.host.owned_session().is_some());
    }
}
