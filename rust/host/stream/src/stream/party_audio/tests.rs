//! Unit tests for Couch Party Audio hub registration, mirror lifecycle, wire control, and Native API.

use super::control::{accepted_command, apply_wire_host_output, apply_wire_own_mix};
use super::mirror::{MirrorAvailability, resolve_host_output_state};
use super::*;
use crate::state::test_support::Fixture;
use butterpollo_media_policy::rtsp::Negotiated;
use rubylight_native_api::party_audio::{PartyAudioWrite, reason as api_reason};
use rubylight_protocol::party_audio::{
    DUCK_OFF_Q15, Opcode, PartyAudioCommand, PartyAudioMessage, PartyAudioState as WireState,
    UNITY_GAIN_Q15, flags as wire_flags, pct_to_gain_q15,
};
use std::{sync::mpsc, thread};

#[test]
fn resolve_host_output_disables_mirror_when_audio_already_plays_on_host_speakers() {
    let state = resolve_host_output_state(
        HostOutputMode::RemoteOnly,
        true,
        MirrorAvailability::AlreadyPlayingOnHost("Speakers (Realtek)".into()),
        None,
    );
    assert!(!state.configurable);
    assert_eq!(state.endpoint_name.as_deref(), Some("Speakers (Realtek)"));
    assert_eq!(state.reason.as_deref(), Some(api_reason::DISABLED));
    assert_eq!(
        state.message.as_deref(),
        Some(MIRROR_ALREADY_ON_SPEAKERS_MSG)
    );

    let available = resolve_host_output_state(
        HostOutputMode::RemoteOnly,
        true,
        MirrorAvailability::Available("Speakers (Realtek)".into()),
        None,
    );
    assert!(available.configurable);
    assert_eq!(available.reason, None);
    assert_eq!(available.message, None);

    let guest = resolve_host_output_state(
        HostOutputMode::RemoteOnly,
        false,
        MirrorAvailability::AlreadyPlayingOnHost("Speakers (Realtek)".into()),
        None,
    );
    assert!(!guest.configurable);
    assert_eq!(guest.reason.as_deref(), Some(api_reason::NOT_SESSION_OWNER));
}

#[test]
fn remote_monitor_is_not_registered_and_cannot_push_mirror_or_break_solo_bypass() {
    let f = Fixture::new();
    let hub = PartyHub::new();

    let owner_session = Session::new(f.launch(f.client(0), Role::Stream), Negotiated::default());
    let (owner_slot, owner_controls) = hub.register_stream(&owner_session);
    assert_eq!(owner_slot, 1);
    assert!(!owner_controls.is_active());

    // RemoteMonitor also has `guest().is_none()`, but must never register as a party owner.
    let mut monitor_client = f.client(0);
    monitor_client.uuid = "monitor-client".into();
    let monitor_session = Session::new(
        f.launch(monitor_client, Role::RemoteMonitor),
        Negotiated::default(),
    );
    assert!(monitor_session.launch.guest().is_none());
    let (monitor_slot, _) = hub.register_stream(&monitor_session);
    assert_eq!(monitor_slot, 0);
    assert_eq!(hub.inner.lock().unwrap().participants.len(), 1);
    assert!(
        !owner_controls.is_active(),
        "RemoteMonitor must not disable the 0 ms solo DSP bypass"
    );

    // Activate a test mirror ring and verify only the designated owner launch_id may push.
    let ring = Arc::new(CouchMirrorRing::new());
    *hub.mirror_ring.write().unwrap() = Some(MirrorTap {
        owner_launch_id: hub.inner.lock().unwrap().owner_launch_id.clone(),
        ring: ring.clone(),
    });
    hub.mirror_active.store(true, Ordering::Release);

    hub.push_mirror(&monitor_session.launch.id, &[0.0, 0.0, 0.0, 0.0], 2);
    let mut out = [0.0f32; 4];
    assert_eq!(
        ring.pop_stereo_frames(&mut out),
        0,
        "RemoteMonitor must never write into CouchMirrorRing"
    );

    hub.push_mirror(&owner_session.launch.id, &[0.5, -0.5, 0.25, -0.25], 2);
    assert_eq!(ring.pop_stereo_frames(&mut out), 2);
    assert_eq!(out, [0.5, -0.5, 0.25, -0.25]);

    // If a second non-guest Role::Stream overlaps briefly during reconnect, designation moves
    // atomically to the new owner so the old owner cannot race the single-producer ring.
    let reconnect_session =
        Session::new(f.launch(f.client(0), Role::Stream), Negotiated::default());
    let (reconnect_slot, _) = hub.register_stream(&reconnect_session);
    assert_ne!(reconnect_slot, 0);

    hub.push_mirror(&owner_session.launch.id, &[0.9, 0.9], 2);
    assert_eq!(
        ring.pop_stereo_frames(&mut out),
        0,
        "superseded owner launch_id must not race CouchMirrorRing"
    );
    hub.push_mirror(&reconnect_session.launch.id, &[0.75, -0.75], 2);
    assert_eq!(ring.pop_stereo_frames(&mut out), 1);
    assert_eq!(&out[..2], &[0.75, -0.75]);
}

#[test]
fn mirror_lifecycle_serializes_teardown_before_new_start_and_ignores_stale_faults() {
    let f = Fixture::new();
    let hub = f.host.party_audio.clone();

    // Hold `mirror_lifecycle` to simulate an in-flight teardown/recovery; a concurrent
    // `teardown` / `set_host_output_mode` must block until the prior lifecycle completes.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();

    let guard = hub.mirror_lifecycle.lock().unwrap();
    let hub_bg = hub.clone();
    let dir = f.host.directory.clone();
    let worker = std::thread::spawn(move || {
        entered_tx.send(()).unwrap();
        hub_bg.teardown(&dir);
        done_tx.send(()).unwrap();
    });
    entered_rx.recv().unwrap();
    // While the first lifecycle holds the mutex, the second must not finish early.
    assert!(
        done_rx.recv_timeout(Duration::from_millis(40)).is_err(),
        "teardown must serialize behind mirror_lifecycle"
    );
    release_tx.send(()).unwrap();
    let _ = release_rx.recv();
    drop(guard);
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("teardown completes once lifecycle lock releases");
    worker.join().unwrap();

    // Stale mirror fault from an older generation must not clobber a newer active mirror.
    {
        let mut inner = hub.inner.lock().unwrap();
        inner.host_output_mode = HostOutputMode::CouchMirror;
        inner.mirror_generation = 2;
        inner.mirror_fault = None;
    }
    hub.mirror_active.store(true, Ordering::Release);
    hub.on_mirror_fault(&f.host, 1, "stale fault".into());
    assert_eq!(
        hub.inner.lock().unwrap().host_output_mode,
        HostOutputMode::CouchMirror
    );
    assert!(hub.mirror_active.load(Ordering::Acquire));

    // Matching generation clears mirror state cleanly without touching mirror_lifecycle.
    let _held_lifecycle = hub.mirror_lifecycle.lock().unwrap();
    hub.on_mirror_fault(&f.host, 2, "real device loss".into());
    assert_eq!(
        hub.inner.lock().unwrap().host_output_mode,
        HostOutputMode::RemoteOnly
    );
    assert_eq!(
        hub.inner.lock().unwrap().mirror_fault.as_deref(),
        Some("real device loss")
    );
    assert!(!hub.mirror_active.load(Ordering::Acquire));
}

fn loopback_wake_pair() -> (Arc<UdpSocket>, UdpSocket) {
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.connect(rx.local_addr().unwrap()).unwrap();
    (Arc::new(tx), rx)
}

fn opted_in_session(f: &Fixture, uuid: &str, guest: bool) -> Arc<Session> {
    let mut client = f.client(0);
    client.uuid = uuid.into();
    client.name = uuid.into();
    f.host.paired.write().unwrap().clients.push(client.clone());
    let mut launch = f.launch(client, Role::Stream);
    launch
        .options
        .insert(party_audio::LAUNCH_PARAMETER.into(), "1".into());
    if guest {
        launch.options.insert(
            butterpollo_session::multiclient::LAUNCH_OPTION.into(),
            "1".into(),
        );
    }
    Session::new(launch, Negotiated::default())
}

/// Speaking on `0x554C` without the launch opt-in DESCRIBE gated
/// (`rlPartyAudio=1` on a Stream launch) is ignored before registration,
/// however valid the command; an opted-in stream's command is accepted.
#[test]
fn speaking_without_opt_in_is_ignored() {
    let f = Fixture::new();
    let cmd = PartyAudioCommand {
        opcode: Opcode::SetOwnMix,
        flags: 0,
        revision: 0,
        game_gain_q15: pct_to_gain_q15(80, 100),
        voice_gain_q15: UNITY_GAIN_Q15,
        duck_depth_q15: DUCK_OFF_Q15,
        target_pan_q15: 0,
        target_slot_id: 0,
    };
    let wire = PartyAudioMessage::Command(cmd).encode().unwrap();

    let stock = Session::new(f.launch(f.client(0), Role::Stream), Negotiated::default());
    assert_eq!(
        PeerPartyAudio::from_launch(&stock.launch),
        PeerPartyAudio::Ignored
    );
    assert_eq!(accepted_command(&stock, &wire), None);

    let opted_in = opted_in_session(&f, "peer-speaking", false);
    assert_eq!(accepted_command(&opted_in, &wire), Some(cmd));
}

#[test]
fn send_outgoing_fast_path_skips_inner_lock_when_idle_or_not_opted_in() {
    let f = Fixture::new();
    let hub = Arc::new(PartyHub::new());
    let (wake, _wake_rx) = loopback_wake_pair();

    // 1) Stock (non-opted-in) peer never touches `PartyHub::inner`.
    let stock_session = Session::new(f.launch(f.client(0), Role::Stream), Negotiated::default());
    let stock_state = PeerPartyAudio::from_launch(&stock_session.launch);
    assert_eq!(stock_state, PeerPartyAudio::Ignored);
    {
        let _held_inner = hub.inner.lock().unwrap();
        let hub_bg = hub.clone();
        let wake_bg = wake.clone();
        let stock_bg = stock_session.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let t = thread::spawn(move || {
            let mut state = stock_state;
            let frames = hub_bg.take_outgoing_for_peer(&wake_bg, &mut state, &stock_bg);
            done_tx.send((state, frames)).unwrap();
        });
        let (state, frames) = done_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("stock peer fast path must not touch PartyHub::inner");
        t.join().unwrap();
        assert_eq!(state, PeerPartyAudio::Ignored);
        assert!(frames.is_empty());
    }

    // 2) Opted-in peers settle once via NeedsWake -> Active, drain initial StateSync, and then
    //    skip `PartyHub::inner` completely while `outgoing_pending` is false.
    let peer_a = opted_in_session(&f, "peer-a", false);
    let peer_b = opted_in_session(&f, "peer-b", true);
    let mut state_a = PeerPartyAudio::from_launch(&peer_a.launch);
    let mut state_b = PeerPartyAudio::from_launch(&peer_b.launch);
    assert_eq!(state_a, PeerPartyAudio::NeedsWake);
    assert_eq!(state_b, PeerPartyAudio::NeedsWake);

    let initial_a = hub.take_outgoing_for_peer(&wake, &mut state_a, &peer_a);
    assert_eq!(state_a, PeerPartyAudio::Active);
    assert_eq!(initial_a.len(), 1);
    assert!(!hub.has_outgoing());

    let initial_b = hub.take_outgoing_for_peer(&wake, &mut state_b, &peer_b);
    assert_eq!(state_b, PeerPartyAudio::Active);
    assert_eq!(initial_b.len(), 1);
    // Joining B also broadcast an update to A, so `outgoing_pending` stays true until A drains.
    assert!(hub.has_outgoing());
    let join_a = hub.take_outgoing_for_peer(&wake, &mut state_a, &peer_a);
    assert_eq!(join_a.len(), 1);
    assert!(!hub.has_outgoing());

    // Hold `hub.inner` and prove idle Active peers return immediately without locking `inner`.
    {
        let _held_inner = hub.inner.lock().unwrap();
        let hub_bg = hub.clone();
        let wake_bg = wake.clone();
        let a_bg = peer_a.clone();
        let b_bg = peer_b.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let t = thread::spawn(move || {
            let mut sa = state_a;
            let mut sb = state_b;
            let fa = hub_bg.take_outgoing_for_peer(&wake_bg, &mut sa, &a_bg);
            let fb = hub_bg.take_outgoing_for_peer(&wake_bg, &mut sb, &b_bg);
            done_tx.send((fa, fb)).unwrap();
        });
        let (fa, fb) = done_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("idle Active peers must not lock PartyHub::inner");
        t.join().unwrap();
        assert!(fa.is_empty());
        assert!(fb.is_empty());
    }

    // 3) Queueing a frame for A only must keep `outgoing_pending` true when B drains first.
    apply_wire_own_mix(
        &hub,
        &wake,
        &peer_a,
        &PartyAudioCommand {
            opcode: Opcode::SetOwnMix,
            flags: 0,
            revision: 0,
            game_gain_q15: pct_to_gain_q15(80, 100),
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    assert!(hub.has_outgoing());
    assert!(
        hub.take_outgoing_for_peer(&wake, &mut state_b, &peer_b)
            .is_empty()
    );
    assert!(
        hub.has_outgoing(),
        "draining peer B must not clear outgoing_pending while peer A still has a frame"
    );
    let updated_a = hub.take_outgoing_for_peer(&wake, &mut state_a, &peer_a);
    assert_eq!(updated_a.len(), 1);
    assert!(!hub.has_outgoing());
}

#[test]
fn api_state_and_apply_api_write_probe_endpoint_without_holding_inner() {
    let f = Fixture::new();
    let client = f.client(u32::MAX);
    let session = Session::new(
        f.launch(client.clone(), Role::Stream),
        Negotiated::default(),
    );
    f.host
        .sessions
        .lock()
        .unwrap()
        .active
        .insert(session.launch.id.clone(), session.clone());

    let mut read_probed = false;
    let state = f
        .host
        .party_audio
        .api_state_with_probe(&f.host, &client, || {
            assert!(
                f.host.party_audio.inner.try_lock().is_ok(),
                "api_state must not hold PartyHub::inner during mirror_endpoint probe"
            );
            read_probed = true;
            MirrorAvailability::Available("Speakers (Probe)".into())
        });
    assert!(read_probed);
    assert!(state.active);
    assert!(state.host_output.configurable);
    assert_eq!(
        state.host_output.endpoint_name.as_deref(),
        Some("Speakers (Probe)")
    );

    let write = PartyAudioWrite {
        own_mix: Some(rubylight_native_api::party_audio::OwnMixWrite {
            game_volume_pct: Some(75),
            voice_volume_pct: None,
            ducking: None,
            muted: None,
        }),
        slot_updates: Vec::new(),
        host_output_mode: None,
    };
    let mut write_probed = false;
    let updated = f
        .host
        .party_audio
        .apply_api_write_with_probe(&f.host, &client, &write, || {
            assert!(
                f.host.party_audio.inner.try_lock().is_ok(),
                "apply_api_write must not hold PartyHub::inner during mirror_endpoint probe"
            );
            write_probed = true;
            MirrorAvailability::AlreadyPlayingOnHost("Speakers (Direct)".into())
        })
        .expect("valid write succeeds");
    assert!(write_probed);
    assert_eq!(updated.own_mix.game_volume_pct, 75);
    assert!(!updated.host_output.configurable);
    assert_eq!(
        updated.host_output.reason.as_deref(),
        Some(api_reason::DISABLED)
    );
}

#[test]
fn offloaded_host_output_and_unregister_preserve_fifo_order_and_emit_state_sync() {
    let f = Fixture::new();
    let hub = f.host.party_audio.clone();
    hub.logical_mirror_only.store(true, Ordering::Release);

    let owner = opted_in_session(&f, "owner-fifo", false);
    let guest = opted_in_session(&f, "guest-fifo", true);
    let (owner_wake, _owner_wake_rx) = loopback_wake_pair();
    let (guest_wake, guest_wake_rx) = loopback_wake_pair();
    let mut owner_state = PeerPartyAudio::from_launch(&owner.launch);
    let mut guest_state = PeerPartyAudio::from_launch(&guest.launch);

    let _ = hub.take_outgoing_for_peer(&owner_wake, &mut owner_state, &owner);
    let _ = hub.take_outgoing_for_peer(&guest_wake, &mut guest_state, &guest);
    let _ = hub.take_outgoing_for_peer(&owner_wake, &mut owner_state, &owner);
    let mut drain_buf = [0u8; 16];
    while guest_wake_rx.recv(&mut drain_buf).is_ok() {}

    // Hold `mirror_lifecycle` to simulate a slow CouchMirror::start / WASAPI recovery.
    // Both wire SetHostOutput and async unregister must return immediately without blocking.
    let lifecycle_guard = hub.mirror_lifecycle.lock().unwrap();
    let started = Instant::now();
    apply_wire_host_output(
        &f.host,
        &owner_wake,
        &owner,
        &PartyAudioCommand {
            opcode: Opcode::SetHostOutput,
            flags: wire_flags::HOST_COUCH_MIRROR,
            revision: 0,
            game_gain_q15: UNITY_GAIN_Q15,
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    hub.unregister_stream_async(&f.host, &owner.launch.id);
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "wire SetHostOutput and async unregister must never block on mirror_lifecycle"
    );
    assert_eq!(
        hub.inner.lock().unwrap().participants.len(),
        2,
        "tasks remain serialized behind mirror_lifecycle until it releases"
    );
    drop(lifecycle_guard);

    // Wait for the serialized worker to run SetHostOutput(CouchMirror) then Unregister(owner).
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut guest_frames = Vec::new();
    while Instant::now() < deadline {
        let _ = guest_wake_rx.recv(&mut drain_buf);
        guest_frames.extend(hub.take_outgoing_for_peer(&guest_wake, &mut guest_state, &guest));
        if guest_frames.len() >= 2 && hub.inner.lock().unwrap().participants.len() == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(hub.inner.lock().unwrap().participants.len(), 1);
    assert!(
        guest_frames.len() >= 2,
        "expected StateSync for SetHostOutput followed by StateSync for owner unregister, got {}",
        guest_frames.len()
    );
    let decoded: Vec<WireState> = guest_frames
        .iter()
        .map(|b| WireState::decode(b).expect("valid WireState"))
        .collect();
    // FIFO order: first broadcast had 2 slots with CouchMirror enabled; second had 1 slot.
    assert_eq!(decoded[0].slots.len(), 2);
    assert_ne!(decoded[0].flags & wire_flags::HOST_COUCH_MIRROR, 0);
    assert_eq!(decoded.last().unwrap().slots.len(), 1);

    // Last-stream FIFO check: enqueue SetHostOutput(CouchMirror) then unregister the last stream
    // while holding `mirror_lifecycle`; unregister must win after SetHostOutput finishes.
    let lifecycle_guard = hub.mirror_lifecycle.lock().unwrap();
    {
        hub.inner.lock().unwrap().host_output_mode = HostOutputMode::RemoteOnly;
    }
    // Grant guest host_control so its SetHostOutput is admitted.
    f.host
        .paired
        .write()
        .unwrap()
        .clients
        .iter_mut()
        .find(|c| c.uuid == guest.launch.client.uuid)
        .unwrap()
        .perm = u32::MAX;
    apply_wire_host_output(
        &f.host,
        &guest_wake,
        &guest,
        &PartyAudioCommand {
            opcode: Opcode::SetHostOutput,
            flags: wire_flags::HOST_COUCH_MIRROR,
            revision: 0,
            game_gain_q15: UNITY_GAIN_Q15,
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    hub.unregister_stream_async(&f.host, &guest.launch.id);
    drop(lifecycle_guard);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !hub.is_empty() {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(hub.is_empty());
    assert_eq!(
        hub.inner.lock().unwrap().host_output_mode,
        HostOutputMode::RemoteOnly,
        "FIFO unregister after SetHostOutput must leave host output reset to RemoteOnly"
    );
}

#[test]
fn set_host_output_rejected_after_teardown_epoch_bump_under_mirror_lifecycle() {
    let f = Fixture::new();
    let hub = f.host.party_audio.clone();
    hub.logical_mirror_only.store(true, Ordering::Release);

    let owner = opted_in_session(&f, "owner-teardown-race", false);
    let _ = hub.register_stream(&owner);
    let initial_epoch = hub.teardown_epoch.load(Ordering::Acquire);

    // Hold `mirror_lifecycle` to simulate `teardown()` running concurrently while an async
    // `SetHostOutput(CouchMirror)` worker already passed its pre-lock check and waits on
    // `mirror_lifecycle`.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let guard = hub.mirror_lifecycle.lock().unwrap();
    let host_bg = f.host.clone();
    let owner_weak = Arc::downgrade(&owner);
    let worker = thread::spawn(move || {
        entered_tx.send(()).unwrap();
        let result = host_bg.party_audio.set_host_output_mode(
            &host_bg,
            HostOutputMode::CouchMirror,
            Some(initial_epoch),
            Some(&owner_weak),
        );
        done_tx.send(result).unwrap();
    });
    entered_rx.recv().unwrap();
    assert!(
        done_rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "set_host_output_mode must wait on mirror_lifecycle"
    );

    // Teardown bumps `teardown_epoch` and completes while participants are still registered.
    hub.teardown_epoch.fetch_add(1, Ordering::AcqRel);
    drop(guard);

    let result = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker finishes once mirror_lifecycle releases");
    worker.join().unwrap();
    assert!(
        result.is_err(),
        "SetHostOutput(CouchMirror) must be rejected after teardown_epoch bumped"
    );
    assert_eq!(
        hub.inner.lock().unwrap().host_output_mode,
        HostOutputMode::RemoteOnly
    );

    // A stopping session is also rejected under `mirror_lifecycle` even at the current epoch.
    let current_epoch = hub.teardown_epoch.load(Ordering::Acquire);
    owner.stop();
    assert!(
        hub.set_host_output_mode(
            &f.host,
            HostOutputMode::CouchMirror,
            Some(current_epoch),
            Some(&Arc::downgrade(&owner)),
        )
        .is_err()
    );
    assert_eq!(
        hub.inner.lock().unwrap().host_output_mode,
        HostOutputMode::RemoteOnly
    );

    // Host stop also blocks any new mirror start.
    let fresh_owner = opted_in_session(&f, "owner-host-stop", false);
    let _ = hub.register_stream(&fresh_owner);
    f.host.stop.store(true, Ordering::Release);
    assert!(
        hub.set_host_output_mode(
            &f.host,
            HostOutputMode::CouchMirror,
            Some(current_epoch),
            Some(&Arc::downgrade(&fresh_owner)),
        )
        .is_err()
    );
    assert_eq!(
        hub.inner.lock().unwrap().host_output_mode,
        HostOutputMode::RemoteOnly
    );
}
