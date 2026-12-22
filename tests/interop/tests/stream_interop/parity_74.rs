//! End-to-end host ↔ Nightjar interop tests for 7.4 transport, crypto, and recovery parity:
//! - GF(2^16) Leopard-RS video FEC + ChaCha20-Poly1305 video + acked LTR `extra_flags`
//! - ChaCha20-Poly1305 control stream
//! - Authenticated AEAD audio (AES-128-GCM & ChaCha20-Poly1305) with 4+2 FEC and loss-gated repeats
//! - Cert-bound SPAKE2 pairing over real host HTTPS (success, wrong PIN, MITM fingerprint mismatch)
//! - Full RTSP/launch capability negotiation with `fec_gf16`, `chacha20`, `audio_aead`, `rlLtrAck=1`

use anyhow::Result;
use butterpollo_crypto::aead_media::{MediaSuite, derive_chacha20_session_key};
use butterpollo_media_policy::{
    fec_gf16::Gf16Fec,
    packet::{AudioPacketizer, ControlCiphers, FrameOptions, VideoPacketizer},
};
use butterpollo_stream::stream::reconnect_harness::Harness;
use nightjar_core::{
    audio::{AudioConfig, AudioEncryption, AudioOutput, AudioReceiver},
    control::wire::{Opener as ControlOpener, Sealer as ControlSealer},
    http::{ClientIdentity, Error as HttpError, HostClient, PairResult},
    sdp::VIDEO_FORMAT_H264,
    video::{FrameType, VideoConfig, VideoEvent, VideoReceiver, VideoSignal},
};
use std::sync::Arc;
use std::time::Duration;

const TEST_KEY: [u8; 16] = *b"parity74-key-016";
const TEST_KEY_ID: u32 = 42;

#[test]
fn gf16_and_chacha20_video_with_ltr_extra_flags_round_trips_host_to_nightjar() {
    let chacha_key = *derive_chacha20_session_key(&TEST_KEY, TEST_KEY_ID);
    let mut host = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 25,
        min_fec: 2,
        key: Some(TEST_KEY),
    };
    let mut client = VideoReceiver::new(VideoConfig {
        format: VIDEO_FORMAT_H264,
        packet_size: 1392,
        app_version: [7, 1, 431, -1],
        rfi: true,
        pyrowave_records: false,
        colorspace: 1,
        encryption_key: Some(TEST_KEY),
        early_chunks: false,
        capture_timing: false,
    });
    client.enable_gf16();
    client.enable_chacha20(chacha_key);

    // Frame 1: IDR access unit with SPS + PPS + IDR slice, marked LTR (extra_flags = 0x01).
    let mut idr = Vec::new();
    idr.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e]); // SPS
    idr.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80]); // PPS
    idr.extend_from_slice(&[0, 0, 0, 1, 0x65]); // IDR slice
    idr.extend_from_slice(&vec![0xAB; 12_000]);

    let mut packets = host
        .encode_gf16_with_options(
            &idr,
            true,
            false,
            90_000,
            1_500,
            Gf16Fec::of(&host),
            FrameOptions {
                extra_flags: butterpollo_media_policy::ltr::EXTRA_FLAG_LTR_FRAME,
                chacha_key: Some(chacha_key),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(packets.len() >= 12);

    // Tampered copy is rejected by ChaCha20-Poly1305 before reaching the assembler.
    let mut tampered = packets[0].clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x80;
    let mut events = Vec::new();
    client.receive(&tampered, 1_000, &mut events);
    assert_eq!(client.stats().decrypt_failures, 1);

    // Drop two data shards; GF(2^16) Leopard-RS parity must reconstruct them.
    packets.remove(2);
    packets.remove(0);
    for (i, pkt) in packets.iter().enumerate() {
        client.receive(pkt, 2_000 + i as u64 * 50, &mut events);
    }
    assert_eq!(client.stats().decrypt_failures, 1);
    assert_eq!(client.current_frame_number(), 1);
    assert!(
        client.stats().packets_recovered >= 2,
        "expected >= 2 GF(2^16) recovered shards, got {}",
        client.stats().packets_recovered
    );
    let frame = events
        .iter()
        .find_map(|e| match e {
            VideoEvent::Frame(f) => Some(f),
            _ => None,
        })
        .expect("IDR frame should reassemble from GF(2^16) parity");
    assert_eq!(frame.number, 1);
    assert_eq!(frame.frame_type, FrameType::Idr);
    assert!(!frame.after_invalidation);
    assert!(
        events.iter().any(|e| matches!(
            e,
            VideoEvent::Signal(VideoSignal::FrameReceived {
                frame: 1,
                ltr: true
            })
        )),
        "host extra_flags=0x01 must trigger Nightjar LTR FrameReceived signal"
    );

    // Mark IDR decoded so frame 2 (type 5 after_invalidation repair anchor) is delivered cleanly.
    client.frame_decoded(FrameType::Idr);
    events.clear();
    let mut repair = vec![0, 0, 0, 1, 0x41];
    repair.extend_from_slice(&vec![0x55; 4_000]);
    let repair_packets = host
        .encode_gf16_with_options(
            &repair,
            false,
            true,
            91_500,
            1_000,
            Gf16Fec::of(&host),
            FrameOptions {
                extra_flags: 0,
                chacha_key: Some(chacha_key),
                ..Default::default()
            },
        )
        .unwrap();
    for (i, pkt) in repair_packets.iter().enumerate() {
        client.receive(pkt, 18_000 + i as u64 * 50, &mut events);
    }
    let repair_frame = events
        .iter()
        .find_map(|e| match e {
            VideoEvent::Frame(f) => Some(f),
            _ => None,
        })
        .expect("repair anchor frame should reassemble");
    assert_eq!(repair_frame.number, 2);
    assert_eq!(repair_frame.frame_type, FrameType::P);
    assert!(
        repair_frame.after_invalidation,
        "type-5 frame must set Frame::after_invalidation for ReanchorGate"
    );
}

#[test]
fn gf16_with_capture_timing_preserves_host_timestamp_and_payload() {
    let chacha_key = *derive_chacha20_session_key(&TEST_KEY, TEST_KEY_ID);
    let mut host = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 25,
        min_fec: 2,
        key: Some(TEST_KEY),
    };
    let mut client = VideoReceiver::new(VideoConfig {
        format: VIDEO_FORMAT_H264,
        packet_size: 1392,
        app_version: [7, 1, 431, -1],
        rfi: true,
        pyrowave_records: false,
        colorspace: 1,
        encryption_key: Some(TEST_KEY),
        early_chunks: false,
        capture_timing: true,
    });
    client.enable_gf16();
    client.enable_chacha20(chacha_key);

    let mut idr = Vec::new();
    idr.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e]);
    idr.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80]);
    idr.extend_from_slice(&[0, 0, 0, 1, 0x65]);
    idr.extend_from_slice(&vec![0xCD; 6_000]);

    let capture_us = 123_456_789u64;
    let mut packets = host
        .encode_gf16_with_options(
            &idr,
            true,
            false,
            90_000,
            1_200,
            Gf16Fec::of(&host),
            FrameOptions {
                extra_flags: 0,
                chacha_key: Some(chacha_key),
                capture_start_us: Some(capture_us),
            },
        )
        .unwrap();
    // Drop shard 0 (containing the 16-byte frame header + capture timestamp) to prove parity
    // reconstruction restores both the capture-start timestamp and the H.264 SPS/PPS/IDR bytes.
    packets.remove(0);
    let mut events = Vec::new();
    for (i, pkt) in packets.iter().enumerate() {
        client.receive(pkt, 5_000 + i as u64 * 40, &mut events);
    }
    let frame = events
        .iter()
        .find_map(|e| match e {
            VideoEvent::Frame(f) => Some(f),
            _ => None,
        })
        .expect("GF(2^16) frame with capture_timing should reassemble after shard-0 loss");
    assert_eq!(frame.number, 1);
    assert_eq!(frame.frame_type, FrameType::Idr);
    assert_eq!(frame.capture_start_host_us, capture_us);
    assert_eq!(frame.host_processing_latency, 12);
}

#[test]
fn control_chacha20_host_and_nightjar_round_trip_and_reject_tamper() {
    let chacha_key = *derive_chacha20_session_key(&TEST_KEY, TEST_KEY_ID);
    let mut host_ciphers = ControlCiphers::default();
    let mut client_sealer = ControlSealer::new_chacha20(&chacha_key);
    let mut client_opener = ControlOpener::new_chacha20(&chacha_key);

    // Client -> Host
    let msg = client_sealer.seal(0x0350, &42u32.to_le_bytes()).unwrap();
    let mut scratch = Vec::new();
    let (seq, kind, payload) = host_ciphers
        .get_with_chacha(&TEST_KEY, true, Some(&chacha_key))
        .open_into(&msg, &mut scratch)
        .unwrap();
    assert_eq!((seq, kind, payload), (0, 0x0350, &42u32.to_le_bytes()[..]));

    // Host -> Client
    let host_msg = host_ciphers
        .get_with_chacha(&TEST_KEY, true, Some(&chacha_key))
        .seal(7, 0x010e, &[1, 2, 3])
        .unwrap();
    assert_eq!(client_opener.open(&host_msg), Ok((0x010e, vec![1, 2, 3])));
    // Replay rejected
    assert!(client_opener.open(&host_msg).is_err());
    // Tamper rejected
    let mut tampered = host_ciphers
        .get_with_chacha(&TEST_KEY, true, Some(&chacha_key))
        .seal(8, 0x010e, &[9])
        .unwrap();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    assert!(client_opener.open(&tampered).is_err());
}

#[test]
fn audio_aead_recovers_drops_via_repeats_and_fec_and_rejects_tamper() {
    for suite in [MediaSuite::Aes128Gcm, MediaSuite::ChaCha20Poly1305] {
        let mut host = AudioPacketizer::with_aead(TEST_KEY, TEST_KEY_ID, suite, 5);
        host.set_redundant(true);
        let mut iv = [0u8; 16];
        iv[..4].copy_from_slice(&TEST_KEY_ID.to_be_bytes());
        let mut client = AudioReceiver::new(AudioConfig {
            packet_duration_ms: 5,
            encryption: Some(AudioEncryption { key: TEST_KEY, iv }),
        });
        client.enable_aead(suite, TEST_KEY, TEST_KEY_ID);

        // Warm up block 0 (AudioQueue synchronizes on the first block boundary, playing from seq 4).
        let mut received = Vec::new();
        let mut now_us = 1_000u64;
        let mut cleared_backlog = false;
        for seq in 0u8..16 {
            let payload = vec![seq.wrapping_add(10); 64];
            let packets = host.encode(&payload).unwrap();
            for pkt in packets {
                // Drop the first transmission of seq 6 (will be rescued by its repeat on seq 7!).
                if seq == 6 && pkt[1] == 97 && u16::from_be_bytes([pkt[2], pkt[3]]) == 6 {
                    continue;
                }
                now_us += 1_000;
                client.receive(&pkt, now_us, &mut |out| {
                    if let AudioOutput::Packet(bytes) = out {
                        received.push(bytes.to_vec());
                    }
                });
                if !cleared_backlog {
                    client.receive_timeout();
                    cleared_backlog = true;
                }
            }
        }
        assert_eq!(client.stats().decrypt_failures, 0, "{suite:?}");
        assert!(
            received.iter().any(|p| p.len() == 64 && p[0] == 16),
            "dropped seq 6 must be recovered by its AEAD repeat ({suite:?})"
        );
        // Tampering an AEAD audio packet must fail authentication and increment decrypt_failures.
        let mut bad = host.encode(&[0xEE; 64]).unwrap().remove(0);
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        client.receive(&bad, now_us + 5_000, &mut |_| {});
        assert_eq!(client.stats().decrypt_failures, 1, "{suite:?}");
    }
}

#[test]
fn audio_aead_rs_fec_recovers_dropped_shards_for_standard_and_hires_pcm() {
    // Test both standard 5 ms Opus/PCM (timestamp_step = 5) and Hi-Res 24-bit/96 kHz stereo PCM
    // (timestamp_step = 200 frames/packet) with repeats OFF so recovery relies solely on 4+2 RS-FEC.
    for (suite, packet_ms, ts_step, payload_len) in [
        (MediaSuite::Aes128Gcm, 5u32, 5u32, 64usize),
        (MediaSuite::ChaCha20Poly1305, 2u32, 200u32, 1200usize),
    ] {
        let mut host = AudioPacketizer::with_aead(TEST_KEY, TEST_KEY_ID, suite, ts_step);
        host.set_redundant(false);
        let mut iv = [0u8; 16];
        iv[..4].copy_from_slice(&TEST_KEY_ID.to_be_bytes());
        let mut client = AudioReceiver::new(AudioConfig {
            packet_duration_ms: packet_ms,
            encryption: Some(AudioEncryption { key: TEST_KEY, iv }),
        });
        client.set_timestamp_step(ts_step);
        client.enable_aead(suite, TEST_KEY, TEST_KEY_ID);

        let mut received = Vec::new();
        let mut now_us = 1_000u64;
        let mut cleared_backlog = false;
        for seq in 0u8..16 {
            let payload = vec![seq.wrapping_add(0x40); payload_len];
            let packets = host.encode(&payload).unwrap();
            for pkt in packets {
                // Drop 2 of the 4 data shards in block 2 (seq 8 and seq 10); 4+2 RS-FEC must
                // reconstruct both exact RTP headers (including ROC + timestamp_step) and AEAD tags.
                if pkt[1] == 97 {
                    let wire_seq = u16::from_be_bytes([pkt[2], pkt[3]]);
                    if wire_seq == 8 || wire_seq == 10 {
                        continue;
                    }
                }
                now_us += 1_000;
                client.receive(&pkt, now_us, &mut |out| {
                    if let AudioOutput::Packet(bytes) = out {
                        received.push(bytes.to_vec());
                    }
                });
                if !cleared_backlog {
                    client.receive_timeout();
                    cleared_backlog = true;
                }
            }
        }
        assert_eq!(
            client.stats().decrypt_failures,
            0,
            "{suite:?} step={ts_step}"
        );
        assert!(
            client.stats().packet_count_fec_recovered >= 2,
            "expected >= 2 RS-FEC recovered shards, got {}",
            client.stats().packet_count_fec_recovered
        );
        assert!(
            received
                .iter()
                .any(|p| p.len() == payload_len && p[0] == 0x48),
            "RS-FEC recovered seq 8 must pass AEAD verification (step={ts_step})"
        );
        assert!(
            received
                .iter()
                .any(|p| p.len() == payload_len && p[0] == 0x4A),
            "RS-FEC recovered seq 10 must pass AEAD verification (step={ts_step})"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spake2_pairing_over_real_host_https_succeeds_and_rejects_wrong_pin() -> Result<()> {
    let h = Harness::new(10_000, 1).await?;
    let identity = Arc::new(ClientIdentity::generate()?);
    let client = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
        .with_device_name("Nightjar-SPAKE2");
    let info = client.server_info(true)?;
    assert!(
        info.capabilities
            .has(nightjar_core::http::Feature::PakePairing)
    );
    assert!(info.capabilities.has(nightjar_core::http::Feature::Gf16Fec));
    assert!(
        info.capabilities
            .has(nightjar_core::http::Feature::HiResPcm)
    );
    assert!(
        info.capabilities
            .has(nightjar_core::http::Feature::AudioRedundancy)
    );
    assert!(
        info.capabilities
            .has(nightjar_core::http::Feature::ChaChaCipher)
    );
    assert!(
        info.capabilities
            .has(nightjar_core::http::Feature::AeadAudio)
    );
    assert!(
        info.capabilities
            .has(nightjar_core::http::Feature::AckedLtr)
    );

    // 1. Wrong PIN must fail host confirmation and leave client unpaired.
    let host_for_pin = h.h.clone();
    let pin_task = tokio::spawn(async move {
        for _ in 0..200 {
            let pending = {
                let mut pins = host_for_pin.pins.lock().unwrap();
                pins.pop_first().map(|(_, p)| p)
            };
            if let Some(p) = pending {
                let _ = p.sender.send(("4321".into(), p.name, None, None));
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let info_wrong = info.clone();
    let client_wrong = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
        .with_device_name("Nightjar-SPAKE2");
    let wrong_res =
        tokio::task::spawn_blocking(move || client_wrong.pair(&info_wrong, "9999")).await??;
    pin_task.await?;
    assert_eq!(wrong_res, PairResult::PinWrong);

    // 2. Mismatched QR fingerprint fails with CertificateMismatch before touching the host.
    let info_mitm = info.clone();
    let client_mitm = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
        .with_device_name("Nightjar-SPAKE2");
    let mitm_err = tokio::task::spawn_blocking(move || {
        client_mitm.pair_checked(&info_mitm, "4321", None, Some([0xEE; 32]))
    })
    .await?;
    assert!(
        matches!(mitm_err, Err(HttpError::CertificateMismatch)),
        "expected CertificateMismatch, got {mitm_err:?}"
    );

    // 3. Matching PIN pairs over cert-bound SPAKE2 and unlocks HTTPS /applist.
    let host_for_pin = h.h.clone();
    let pin_task = tokio::spawn(async move {
        for _ in 0..200 {
            let pending = {
                let mut pins = host_for_pin.pins.lock().unwrap();
                pins.pop_first().map(|(_, p)| p)
            };
            if let Some(p) = pending {
                let _ = p.sender.send(("4321".into(), p.name, None, None));
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let info_ok = info.clone();
    let paired_client = tokio::task::spawn_blocking(move || -> Result<(HostClient, PairResult)> {
        let res = client.pair(&info_ok, "4321")?;
        Ok((client, res))
    })
    .await??;
    pin_task.await?;
    let (client, res) = paired_client;
    assert!(matches!(res, PairResult::Paired { .. }), "{res:?}");
    let applist = tokio::task::spawn_blocking(move || client.app_list_raw()).await??;
    assert!(applist.contains("status_code=\"200\""), "{applist}");

    h.finish().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spake2_rejects_bogus_otp_and_locks_out_after_five_abandoned_starts() -> Result<()> {
    let h = Harness::new(10_000, 1).await?;
    let identity = Arc::new(ClientIdentity::generate()?);
    let client = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
        .with_device_name("Nightjar-Lockout");
    let initial_clients = h.h.paired.read().unwrap().clients.len();
    let info = client.server_info(true)?;

    // 1. Bogus OTP/passphrase (both with no active OTP and against a live OTP) must be
    //    rejected immediately and never pair via any decoy/dummy PIN.
    let info_otp = info.clone();
    let client_otp = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
        .with_device_name("Nightjar-Lockout");
    let otp_res = tokio::task::spawn_blocking(move || {
        client_otp.pair_with_passphrase(&info_otp, "0000", "wrong-passphrase")
    })
    .await??;
    assert!(
        !matches!(otp_res, PairResult::Paired { .. }),
        "bogus OTP (no active OTP) must never pair: {otp_res:?}"
    );
    h.h.otp.lock().unwrap().qr = Some(butterpollo_stream::state::OneTimePin {
        pin: "7777".into(),
        passphrase: "correct-passphrase".into(),
        device_name: String::new(),
        created: std::time::Instant::now(),
        misses: Default::default(),
        permission: None,
    });
    let info_otp2 = info.clone();
    let client_otp2 = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
        .with_device_name("Nightjar-Lockout");
    let otp_res2 = tokio::task::spawn_blocking(move || {
        client_otp2.pair_with_passphrase(&info_otp2, "0000", "wrong-passphrase")
    })
    .await??;
    assert!(
        !matches!(otp_res2, PairResult::Paired { .. }),
        "bogus OTP (live OTP mismatch) must never pair: {otp_res2:?}"
    );
    assert_eq!(
        h.h.paired.read().unwrap().clients.len(),
        initial_clients,
        "bogus OTP must not add any paired client"
    );

    // 2. Three more failed plain-PIN starts (where Nightjar rejects host_confirm locally and
    //    never calls /finish) reach PAKE_MAX_ATTEMPTS (5 total), locking out the 6th attempt
    //    with 429 before any PIN prompt is even created!
    for _ in 0..3 {
        let host_for_pin = h.h.clone();
        let pin_task = tokio::spawn(async move {
            for _ in 0..200 {
                let pending = {
                    let mut pins = host_for_pin.pins.lock().unwrap();
                    pins.pop_first().map(|(_, p)| p)
                };
                if let Some(p) = pending {
                    let _ = p.sender.send(("4321".into(), p.name, None, None));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let info_i = info.clone();
        let c_i = HostClient::new("127.0.0.1", h.ports.http, identity.clone())?
            .with_device_name("Nightjar-Lockout");
        let res = tokio::task::spawn_blocking(move || c_i.pair(&info_i, "9999")).await??;
        pin_task.await?;
        assert_eq!(res, PairResult::PinWrong);
    }

    // 6th attempt with plain PIN (no PIN approver task spawned!): must immediately return
    // PinWrong (HTTP 429 lockout) without creating a pending PIN entry or blocking!
    let info_locked = info.clone();
    let locked_res =
        tokio::task::spawn_blocking(move || client.pair(&info_locked, "1234")).await??;
    assert_eq!(locked_res, PairResult::PinWrong);
    assert!(
        h.h.pins.lock().unwrap().is_empty(),
        "locked-out peer must be rejected before creating a pending PIN"
    );

    h.finish().await
}

#[test]
fn gf16_pyrowave_records_envelope_round_trips_host_to_nightjar() {
    use butterpollo_media_policy::fec_gf16::Gf16Fec;
    use butterpollo_media_policy::packet::{FrameOptions, VideoPacketizer};
    use nightjar_core::video::{VideoConfig, VideoEvent, VideoReceiver};

    // Minimal valid PyroWave record stream: 8-byte sequence header (64x64, 1 block, seq=0)
    // followed by one 12-byte block (3 words, seq=0, index=0).
    let mut payload = Vec::new();
    let seq_w0: u32 = 0x8000_0000 | (64 - 1) | ((64 - 1) << 14);
    let seq_w1: u32 = 1;
    payload.extend_from_slice(&seq_w0.to_le_bytes());
    payload.extend_from_slice(&seq_w1.to_le_bytes());
    let blk_w0: u32 = 3 << 16;
    let blk_w1: u32 = 0;
    let blk_w2: u32 = 0xDEAD_BEEF;
    payload.extend_from_slice(&blk_w0.to_le_bytes());
    payload.extend_from_slice(&blk_w1.to_le_bytes());
    payload.extend_from_slice(&blk_w2.to_le_bytes());

    let mut packetizer = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1360,
        fec_percent: 25,
        min_fec: 2,
        key: None,
    };
    let packets = packetizer
        .encode_gf16_with_options(
            payload.as_slice(),
            true,
            false,
            90_000,
            1_500,
            Gf16Fec {
                percentage: 25,
                minimum: 2,
            },
            FrameOptions::default(),
        )
        .expect("GF16 PyroWave packetization");

    let cfg = VideoConfig {
        format: nightjar_core::sdp::VIDEO_FORMAT_PYROWAVE,
        packet_size: 1360,
        app_version: [7, 1, 450, -1],
        rfi: false,
        pyrowave_records: true,
        colorspace: 1,
        encryption_key: None,
        early_chunks: false,
        capture_timing: false,
    };
    let mut receiver = VideoReceiver::new(cfg);
    receiver.enable_gf16();
    let mut events = Vec::new();
    for pkt in &packets {
        receiver.receive(pkt, 10_000, &mut events);
    }

    let frame = events
        .into_iter()
        .find_map(|e| match e {
            VideoEvent::Frame(f) => Some(f),
            _ => None,
        })
        .expect("GF16 PyroWave records frame must reassemble");
    let mut records = rubylight_protocol::pyrowave::Records::default();
    let mut pushed = Vec::new();
    assert!(
        records.push_frame(frame.data(), |pkt| {
            pushed.push(pkt.to_vec());
            true
        }),
        "PyroWave Records parser must accept GF(2^16) reassembled records envelope"
    );
    assert_eq!(pushed.len(), 2, "sequence header + 1 block");

    // Malformed GF(2^16) packet with a bogus future frame_index must not poison receiver state.
    let mut bogus = vec![0u8; 44];
    bogus[0] = 0x90;
    bogus[20..24].copy_from_slice(&999_999u32.to_le_bytes());
    bogus[rubylight_protocol::fec_gf16::MULTI_FEC_FLAGS_OFFSET] =
        0x10 | rubylight_protocol::fec_gf16::MULTI_FEC_FLAG_GF16;
    let mut bogus_events = Vec::new();
    receiver.receive(&bogus, 20_000, &mut bogus_events);
    assert_eq!(
        receiver.current_frame_number(),
        1,
        "malformed GF(2^16) packet must not poison current_frame_number"
    );
    assert!(bogus_events.is_empty());
}
