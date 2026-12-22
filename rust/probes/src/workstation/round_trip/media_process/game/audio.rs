//! An approved synthetic process supplies sound to the regular Nightjar
//! game receiver. Neither endpoint opens a microphone or a system mix.

use super::*;
use butterpollo_crypto::aead_media::MediaSuite;
use nightjar_core::audio::{AudioConfig, AudioOutput, AudioReceiver};

fn negotiated() -> Negotiated {
    Negotiated {
        encryption: 6,
        audio_aead: true,
        ..config()
    }
}

#[test]
fn background_game_audio_follows_the_presented_game_over_udp() {
    for ms in [5, 10, 20] {
        round_trip(ms, false);
        round_trip(ms, true);
    }
}

fn round_trip(ms: u8, drop_pair: bool) {
    let (_, mut host, device, live) = connected();
    let owner = &live.attachment;
    let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
    game.launch(&mut host, owner, || true).unwrap();
    let active = Arc::new(AtomicBool::new(true));
    let check = active.clone();
    let mut config = negotiated();
    config.audio_packet_ms = ms;
    if drop_pair {
        config.cipher_choice = rubylight_protocol::session_cipher::MASK_CHACHA20_POLY1305;
    }
    let session = Session::new(launch(), config);
    let mut window = game
        .open(&mut host, owner, &session, 1392, move || check.load(SeqCst))
        .unwrap();
    assert!(
        !window
            .poll_audio(&mut host, |_| panic!("before first picture"))
            .unwrap()
    );
    expect_wait(&mut window, &mut host);
    expect_wait(&mut window, &mut host);
    assert!(
        window
            .poll(&mut host, window.next_due().unwrap(), |_| true)
            .unwrap()
    );
    let wire = Loopback::new();
    let mut receiver = AudioReceiver::new(AudioConfig {
        packet_duration_ms: ms.into(),
        encryption: None,
    });
    receiver.enable_aead(
        if drop_pair {
            MediaSuite::ChaCha20Poly1305
        } else {
            MediaSuite::Aes128Gcm
        },
        session.launch.key,
        session.launch.key_id,
    );
    let mut got = Vec::new();
    let mut time = 0;
    let expected = tone(ms);
    for index in 0..8_u32 {
        assert!(
            window
                .poll_audio(&mut host, |packets| {
                    let mut datagram = [0; 2048];
                    for packet in packets {
                        assert!(!packet.windows(expected.len()).any(|part| part == expected));
                        if packet[1] == 97 {
                            assert_eq!(
                                u32::from_be_bytes(packet[4..8].try_into().unwrap()),
                                index * u32::from(ms)
                            );
                            if drop_pair && matches!(index, 5 | 6) {
                                continue;
                            }
                        }
                        let size = wire.datagram(packet, &mut datagram);
                        time += 1_000;
                        receiver.receive(&datagram[..size], time, &mut |out| {
                            if let AudioOutput::Packet(bytes) = out {
                                got.push(bytes.to_vec());
                            }
                        });
                        receiver.receive_timeout();
                    }
                    true
                })
                .unwrap()
        );
    }
    assert_eq!(receiver.stats().decrypt_failures, 0);
    assert_eq!(
        receiver.stats().packet_count_fec_recovered,
        if drop_pair { 2 } else { 0 }
    );
    // Nightjar primes its audio queue with one FEC group.
    assert_eq!(got, vec![expected; 4]);
    active.store(false, SeqCst);
    assert!(
        window
            .poll_audio(&mut host, |_| panic!("withdrawn"))
            .is_err()
    );
    active.store(true, SeqCst);
    assert!(
        window
            .poll_audio(&mut host, |_| panic!("old feed"))
            .is_err()
    );
    assert!(window.next_due().is_err());
    assert!(
        game.open(&mut host, owner, &session, 1392, || true)
            .is_err()
    );
}

#[test]
fn background_game_device_loss_before_delivery_stops_audio_and_video() {
    for marker in [LOSS_DURING_AUDIO, LOSS_AFTER_AUDIO, LOSS_DURING_VIDEO] {
        let (calls, mut host, device, live) = connected();
        *calls.media.game_marker.lock().unwrap() = Some(marker);
        let owner = &live.attachment;
        let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
        game.launch(&mut host, owner, || true).unwrap();
        let session = Session::new(launch(), negotiated());
        let mut window = game
            .open(&mut host, owner, &session, 1392, || true)
            .unwrap();
        expect_wait(&mut window, &mut host);
        expect_wait(&mut window, &mut host);
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |_| true)
                .unwrap()
        );
        assert_eq!(calls.media.reaped.load(SeqCst), 0);

        if marker != LOSS_DURING_VIDEO {
            assert!(
                window
                    .poll_audio(&mut host, |_| panic!("late sound"))
                    .is_err()
            );
        } else {
            assert!(window.poll_audio(&mut host, |_| true).unwrap());
            session.idr.store(true, SeqCst);
            expect_wait(&mut window, &mut host);
            assert!(
                window
                    .poll(&mut host, window.next_due().unwrap(), |_| panic!(
                        "late picture"
                    ))
                    .is_err()
            );
        }

        assert!(session.stopping());
        assert!(window.next_due().is_err());
        assert!(
            window
                .poll_audio(&mut host, |_| panic!("retired audio"))
                .is_err()
        );
        assert!(
            window
                .poll(&mut host, Instant::now(), |_| panic!("retired video"))
                .is_err()
        );
        assert_eq!(calls.media.reaped.load(SeqCst), 1);
        assert!(
            game.open(&mut host, owner, &session, 1392, || true)
                .is_err()
        );
        assert_eq!(calls.media.starts.load(SeqCst), 1);
    }
}

#[test]
fn background_game_audio_has_no_plaintext_mixed_or_replacement_route() {
    for mode in [
        config(),
        Negotiated {
            audio_aead: false,
            ..negotiated()
        },
        Negotiated {
            audio_channels: 6,
            ..negotiated()
        },
        Negotiated {
            audio_codec: 8,
            ..negotiated()
        },
        // The synthetic worker has no high quality endpoint.
        Negotiated {
            audio_quality: true,
            ..negotiated()
        },
    ] {
        let (_, mut host, device, live) = connected();
        let owner = &live.attachment;
        let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
        game.launch(&mut host, owner, || true).unwrap();
        let session = Session::new(launch(), mode);
        let mut window = game
            .open(&mut host, owner, &session, 1392, || true)
            .unwrap();
        expect_wait(&mut window, &mut host);
        expect_wait(&mut window, &mut host);
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |_| true)
                .unwrap()
        );
        assert!(
            window
                .poll_audio(&mut host, |_| panic!("wrong route"))
                .is_err()
        );
        assert!(window.next_due().is_err());
    }
}

#[test]
fn background_game_audio_stops_on_loss_during_capture_or_delivery() {
    for fault in ["withdraw", "stop", "roam", "corrupt", "send"] {
        let (calls, mut host, device, live) = connected();
        let owner = &live.attachment;
        let game = Game::select(Mode::Workstation, &device.device, 45).unwrap();
        game.launch(&mut host, owner, || true).unwrap();
        let session = Session::new(launch(), negotiated());
        let check = session.clone();
        let observed = calls.clone();
        let mut window = game
            .open(&mut host, owner, &session, 1392, move || {
                // Three video fragments followed by one fragment per Opus
                // packet. Withdraw after capture, before publishing packet two.
                if observed.media.pictures.load(SeqCst) == 5 {
                    match fault {
                        "withdraw" => return false,
                        "stop" => check.stop(),
                        "roam" => {
                            check.roamed(check.launch.peer, Instant::now());
                        }
                        _ => {}
                    }
                }
                true
            })
            .unwrap();
        expect_wait(&mut window, &mut host);
        expect_wait(&mut window, &mut host);
        assert!(
            window
                .poll(&mut host, window.next_due().unwrap(), |_| true)
                .unwrap()
        );
        assert!(window.poll_audio(&mut host, |_| true).unwrap());
        calls.media.corrupt.store(fault == "corrupt", SeqCst);
        let mut attempted = false;
        assert!(
            window
                .poll_audio(&mut host, |_| {
                    attempted = true;
                    false
                })
                .is_err(),
            "{fault}"
        );
        assert_eq!(attempted, fault == "send", "{fault}");
        assert_eq!(calls.media.pictures.load(SeqCst), 5, "{fault}");
        assert!(window.next_due().is_err());
        assert!(
            window
                .poll_audio(&mut host, |_| panic!("retired route"))
                .is_err()
        );
        assert_eq!(calls.media.reaped.load(SeqCst), 1);
    }
}
