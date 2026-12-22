//! Opt-in Work session endurance over loopback TLS and a separate synthetic
//! video and input process. Audio samples and clipboard contents stay in memory.

use super::*;
use butterpollo_media_policy::workstation::UserChoices;
use host::provider::{CoordinatorPhase, EndConfirmation};
use nightjar_core::work_audio::{Error as AudioError, PLAYBACK_EXPIRY};
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

#[test]
#[ignore = "repeated loopback media and synthetic worker lifecycle"]
fn sustained_channels_survive_input_rebinds_and_release_on_disconnect() {
    let iterations = match std::env::var("RUBYLIGHT_WORKSTATION_ITERATIONS") {
        Err(std::env::VarError::NotPresent) => 128,
        value => value
            .expect("RUBYLIGHT_WORKSTATION_ITERATIONS must be a number")
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=65_536).contains(n))
            .expect("RUBYLIGHT_WORKSTATION_ITERATIONS must be in 1..=65536"),
    };
    // Keep the same TLS, video, audio and clipboard leases for each full run.
    const PER_SESSION: u32 = 128;
    for start in (0..iterations).step_by(PER_SESSION as usize) {
        run_session((iterations - start).min(PER_SESSION), Duration::ZERO);
    }
    eprintln!(
        "Completed {iterations} duplex rounds across {} synthetic Work sessions",
        iterations.div_ceil(PER_SESSION)
    );
}

/// Unlike the restart stress test, keep one worker and the same authenticated
/// connection for the entire interval, including time between bursts.
#[test]
#[ignore = "paced single-worker loopback soak"]
fn continuous_duplex_on_one_worker() {
    let seconds = match std::env::var("RUBYLIGHT_WORKSTATION_SOAK_SECONDS") {
        Err(std::env::VarError::NotPresent) => 60,
        value => value
            .expect("RUBYLIGHT_WORKSTATION_SOAK_SECONDS must be a number")
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=28_800).contains(n))
            .expect("RUBYLIGHT_WORKSTATION_SOAK_SECONDS must be in 1..=28800"),
    };
    let start = Instant::now();
    run_session(seconds * 10, Duration::from_millis(100));
    assert!(start.elapsed() >= Duration::from_secs(u64::from(seconds)));
    eprintln!(
        "Completed {} duplex rounds in {:.1}s on one synthetic Work session",
        seconds * 10,
        start.elapsed().as_secs_f32()
    );
}

#[test]
fn playback_route_lost_during_a_burst_retires_even_the_staged_prefix() {
    let mut p = paired();
    let (speaker, _) = p.bind(Service::Playback);
    p.calls.audio.burst.store(6, SeqCst);
    let calls = p.calls.clone();
    *p.calls.audio.at_delivery.lock().unwrap() = Some(Box::new(move || {
        // Verify the read and first seal. Lose the original port on the
        // second seal, before the burst has been submitted to the socket.
        calls.audio.lose_on_check.store(3, SeqCst);
    }));
    let socket = p.member.transport().connection_id();
    assert!(p.host.send_playback(&mut p.member, &speaker).is_err());
    assert!(p.calls.audio.lost.load(SeqCst));
    assert_eq!(p.host.phase(), CoordinatorPhase::Blocked);
    assert!(socket.upgrade().is_none());
    assert!(
        p.channels
            .receive(&mut p.client, None, |_, _| panic!(), true)
            .is_err()
    );
}

#[test]
fn one_capture_drains_a_bounded_burst_and_skips_stale_blocks_without_sequence_gaps() {
    let mut p = paired();
    let (speaker, play) = p.bind(Service::Playback);
    p.calls.audio.burst.store(10, SeqCst);
    p.calls.audio.expired_prefix.store(2, SeqCst);
    assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
    assert_eq!(p.calls.audio.reads.load(SeqCst), 1);
    for value in 545..549 {
        assert!(matches!(p.device(), Event::Received(r) if r == play));
        p.channels
            .play(&p.client, &play, |samples| {
                assert_eq!(samples, &[value; 480]);
                Ok(())
            })
            .unwrap();
    }
    p.calls.audio.expired_prefix.store(10, SeqCst);
    assert!(!p.host.send_playback(&mut p.member, &speaker).unwrap());
    p.calls.audio.burst.store(1, SeqCst);
    p.calls.audio.expired_prefix.store(0, SeqCst);
    assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
    assert!(matches!(p.device(), Event::Received(r) if r == play));
    p.channels
        .play(&p.client, &play, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();
    assert_eq!(p.calls.media.reaped.load(SeqCst), 0);
}

#[test]
fn expired_playback_is_discarded_and_the_same_route_recovers() {
    let mut p = paired();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
    assert!(matches!(p.device(), Event::Received(r) if r == play));
    std::thread::sleep(PLAYBACK_EXPIRY);
    assert_eq!(
        p.channels
            .play(&p.client, &play, |_| panic!("expired block reached output")),
        Err(AudioError::Stale)
    );
    assert_eq!(
        p.channels
            .play(&p.client, &play, |_| panic!("retried expired block")),
        Err(AudioError::Unavailable)
    );
    p.speak(&mic);
    assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
    assert!(matches!(p.device(), Event::Received(r) if r == play));
    p.channels
        .play(&p.client, &play, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();
    assert_eq!(p.calls.audio.reads.load(SeqCst), 2);
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
    assert_eq!(p.calls.media.reaped.load(SeqCst), 0);
}

#[test]
fn expired_microphone_is_consumed_once_and_the_same_route_recovers() {
    let mut p = paired();
    let (_, mic) = p.bind(Service::Microphone);
    *p.calls.audio.at_delivery.lock().unwrap() =
        Some(Box::new(|| std::thread::sleep(PLAYBACK_EXPIRY)));
    p.speak(&mic);
    assert_eq!(p.calls.audio.writes.load(SeqCst), 0);
    assert!(p.calls.audio.at_delivery.lock().unwrap().is_none());
    p.speak(&mic);
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
    assert_eq!(p.calls.media.reaped.load(SeqCst), 0);
    assert!(p.member.transport().receive_deadline().is_none());
}

fn run_session(rounds: u32, period: Duration) {
    let mut p = paired();
    // DeferredWindow accepts only its negotiated 6000 kbps. A slow test
    // runner can otherwise trigger a real bitrate change mid-session.
    p.feed
        .set_choices(UserChoices {
            lock_bitrate: true,
            ..Default::default()
        })
        .unwrap();
    let (speaker, play) = p.bind(Service::Playback);
    let (_, mic) = p.bind(Service::Microphone);
    let (board, copy) = p.bind(Service::Clipboard);
    let (mut keyboard, mut keys) = p.bind(Service::Input);
    let mut key_downs = 0_u32;
    let mut pointer_events = 0_u32;
    let mut releases = 0_u32;
    let started = Instant::now();
    let mut expired = 0_u32;
    let mut missed_mic = 0_u32;
    let mut max_receive = Duration::ZERO;
    let mut max_handoff = Duration::ZERO;
    let mut max_mic = Duration::ZERO;

    for round in 1..=rounds {
        let pointer = round.is_multiple_of(2);
        if pointer {
            p.button_down(&keys);
            pointer_events += 1;
        } else {
            p.key_down(&keys);
            key_downs += 1;
        }
        assert_eq!(p.client.queued_len(), 0);
        assert!(p.host.send_playback(&mut p.member, &speaker).unwrap());
        let receiving = Instant::now();
        assert!(matches!(p.device(), Event::Received(r) if r == play));
        let received = Instant::now();
        let mut delivered = false;
        let playback = p.channels.play(&p.client, &play, |samples| {
            delivered = true;
            assert_eq!(samples, &[543; 480]);
            Ok(())
        });
        let elapsed = receiving.elapsed();
        let receive = received.duration_since(receiving);
        let handoff = elapsed - receive;
        max_receive = max_receive.max(receive);
        max_handoff = max_handoff.max(handoff);
        if let Err(error) = playback {
            // Stale at playout or already expired on arrival. Record all verified
            // deadline misses in a paced run, then still fail the run at the end.
            assert!(!delivered);
            assert!(
                !period.is_zero()
                    && elapsed >= PLAYBACK_EXPIRY
                    && matches!(error, AudioError::Stale | AudioError::Unavailable),
                "playback in round {round}: {error:?}, receive {receive:?}, handoff {handoff:?}"
            );
            expired += 1;
            eprintln!(
                "Expired playback in round {round}: {error:?}, receive {receive:?}, handoff {handoff:?}"
            );
        } else {
            assert!(delivered, "missing playback in round {round}");
        }
        assert_eq!(
            p.channels
                .play(&p.client, &play, |_| panic!("duplicate playback")),
            Err(AudioError::Unavailable)
        );
        let speaking = Instant::now();
        p.speak(&mic);
        let mic_elapsed = speaking.elapsed();
        max_mic = max_mic.max(mic_elapsed);
        assert_eq!(p.calls.audio.reads.load(SeqCst), round);
        // Acknowledging a valid record does not mean the endpoint wrote it.
        // Keep measuring across an overrun, but still reject any missing write.
        let writes = p.calls.audio.writes.load(SeqCst);
        let expected = round - missed_mic;
        if writes != expected {
            assert!(
                !period.is_zero() && writes + 1 == expected && mic_elapsed >= PLAYBACK_EXPIRY,
                "microphone in round {round}: {writes} of {expected} writes in {mic_elapsed:?}"
            );
            missed_mic += 1;
            eprintln!(
                "Missing microphone write in round {round}, send to host return {mic_elapsed:?}"
            );
        }
        exchange_text(&mut p, &board, &copy, round);

        assert_eq!(
            p.marker(),
            [
                key_downs as u8,
                pointer_events as u8,
                u8::from(!pointer),
                u8::from(pointer),
                releases as u8
            ],
            "held input in round {round}"
        );
        let up = if pointer {
            p.client
                .queue_pointer(p.key, input::VIEW, 320., 240., PointerAction::Up(1))
        } else {
            p.client.queue_key(4, false)
        }
        .unwrap();
        // Alternate the side initiating a stop. A queued release must never
        // reach a replacement subscription, even on the same connection.
        if round.is_multiple_of(7) || round == rounds {
            if pointer {
                p.channels.stop(&mut p.client, &keys).unwrap();
                assert!(matches!(p.server(), Event::Stopped(r) if r == keyboard));
            } else {
                p.host.stop_channel(&mut p.member, &keyboard).unwrap();
                assert!(matches!(p.device(), Event::Stopped(r) if r == keys));
            }
            releases += 1;
            let (new_host, new_client) = p.bind(Service::Input);
            assert!(new_host != keyboard && new_client != keys);
            assert_eq!(
                p.host.stop_channel(&mut p.member, &keyboard),
                Err(ChannelError::Stale)
            );
            assert_eq!(
                p.channels.stop(&mut p.client, &keys),
                Err(ChannelError::Stale)
            );
            assert!(p.channels.dispatch(&mut p.client, &new_client, up).is_err());
            (keyboard, keys) = (new_host, new_client);
        } else {
            p.channels.dispatch(&mut p.client, &keys, up).unwrap();
            assert!(matches!(p.server(), Event::Received(r) if r == keyboard));
            pointer_events += u32::from(pointer);
        }
        assert!(p.client.held_inputs().is_empty());
        assert_eq!(p.client.queued_len(), 0);
        assert_eq!(
            p.marker(),
            [key_downs as u8, pointer_events as u8, 0, 0, releases as u8],
            "release in round {round}"
        );
        assert_eq!(p.calls.media.reaped.load(SeqCst), 0);
        assert!(p.channels.transport().receive_deadline().is_none());
        assert!(p.member.transport().receive_deadline().is_none());
        if !period.is_zero() {
            std::thread::sleep((period * round).saturating_sub(started.elapsed()));
            if round.is_multiple_of(6_000) {
                eprintln!(
                    "Completed {round} duplex rounds, expired {expired}, missed mic {missed_mic}, max receive {max_receive:?}, max handoff {max_handoff:?}, max mic {max_mic:?}"
                );
            }
        }
    }
    // Disconnect with a live key and an unsent release. The worker must exit
    // before dropping the fixture, while the desktop remains resumable.
    p.key_down(&keys);
    assert_eq!(
        p.marker(),
        [
            (key_downs + 1) as u8,
            pointer_events as u8,
            1,
            0,
            releases as u8
        ]
    );
    p.client.queue_key(4, false).unwrap();
    p.channels.close(&mut p.client);
    assert!(p.client.held_inputs().is_empty());
    assert_eq!(p.client.queued_len(), 0);
    assert!(p.client.snapshot().is_none());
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
    assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
    assert_eq!(p.calls.media.reaped.load(SeqCst), 1);
    assert!(!p.calls.signed_out.load(SeqCst));
    let device = DeviceSession::new(&p.owner.device, true, true);
    let resumed = p
        .host
        .resume(AttachRequest {
            device: device.clone(),
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation: p.owner.presentation,
        })
        .unwrap();
    assert_ne!(resumed.attachment.generation, p.owner.generation);
    assert_eq!(p.calls.connected.load(SeqCst), 1);
    p.host
        .end(
            &device,
            resumed.attachment.generation,
            EndConfirmation::EndConfirmed,
        )
        .unwrap();
    assert!(p.calls.signed_out.load(SeqCst));
    assert!(!p.host.has_pending_cleanup());
    assert_eq!((expired, missed_mic), (0, 0), "audio deadlines missed");
}

fn exchange_text(
    p: &mut Pair<impl WindowSource<Encoded = AccessUnit>>,
    board: &Route,
    copy: &Route,
    round: u32,
) {
    let sent = u64::from(round) * 2;
    p.channels
        .copy(&mut p.client, copy, rev(sent), Format::Text, |_, _| {
            Ok(Item::Text(format!("upload {round}")))
        })
        .unwrap();
    // Pair::server uses the initial revision. Take the live destination
    // for every paste so an old or repeated item cannot pass unnoticed.
    let received = p
        .host
        .serve_channels(
            &mut p.member,
            Some((&mut p.sender, &mut p.feed)),
            Some(rev(sent - 1)),
            true,
        )
        .unwrap();
    assert!(matches!(received, Some(Event::Received(r)) if r == *board));
    let current = {
        let mut b = p.calls.board.lock().unwrap();
        assert_eq!(b.current(), rev(sent));
        b.put(Item::Text(format!("download {round}")))
    };
    p.host
        .send_clipboard(&mut p.member, board, current, Format::Text)
        .unwrap();
    let pasted = p
        .channels
        .receive(
            &mut p.client,
            Some(rev(sent)),
            |expected, item| {
                assert_eq!(expected, rev(sent));
                assert_eq!(item, Item::Text(format!("download {round}")));
                Ok(rev(sent + 1))
            },
            true,
        )
        .unwrap();
    assert!(matches!(pasted, Some(Event::Received(r)) if r == *copy));
    assert_eq!(p.calls.board.lock().unwrap().reads, round as usize);
}
