//! Couch Party Audio (`0x554C`) through the real HTTP, RTSP, and encrypted ENet control loop:
//! - Stock clients (no `rlPartyAudio=1`) never see `0x554C` in `DESCRIBE` or receive `0x554C` frames.
//! - Opted-in clients receive `0x554C` in `DESCRIBE` and authoritative `StateSync` snapshots.
//! - Mix updates apply cleanly and non-owner `SetHostOutput` attempts are refused and resynced.

use super::*;
use rubylight_protocol::party_audio::{
    DUCK_SUBTLE_Q15, LAUNCH_PARAMETER, Opcode, PARTY_AUDIO_CONTROL_MESSAGE_TYPE, PartyAudioCommand,
    PartyAudioState, UNITY_GAIN_Q15, flags, pct_to_gain_q15, slot_flags,
};

async fn describe_control_lines(h: &Harness, launch: &Launch, sequence: u32) -> Result<String> {
    let describe = h.rtsp(launch, sequence, "DESCRIBE", "").await?;
    Ok(describe
        .lines()
        .filter(|line| line.starts_with("a=x-rl-control:"))
        .collect::<Vec<_>>()
        .join("|"))
}

fn decoded_states(client: &Client) -> Vec<PartyAudioState> {
    client
        .party_audio
        .lock()
        .unwrap()
        .iter()
        .map(|(_, payload)| PartyAudioState::decode(payload).expect("valid 0x554C StateSync"))
        .collect()
}

fn send_party_command(client: &Client, launch: &Launch, seq: &mut u32, cmd: PartyAudioCommand) {
    let payload = cmd.encode().expect("valid command");
    client.send_encrypted(
        &launch.key,
        *seq,
        PARTY_AUDIO_CONTROL_MESSAGE_TYPE,
        &payload,
    );
    *seq += 1;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stock_moonlight_never_sees_party_audio_describe_or_control_frames() -> Result<()> {
    let h = Harness::new(10_000, 1).await?;
    let stock = h.launch(0, false).await?;
    let lines = describe_control_lines(&h, &stock, 10).await?;
    assert!(
        !lines.contains("0x554c"),
        "stock client must not see 0x554c in DESCRIBE: {lines}"
    );
    let (session, client) = h.play(&stock).await?;
    client.quiet_heartbeat().await;
    client.quiet_heartbeat().await;
    assert!(client.party_audio.lock().unwrap().is_empty());
    assert!(
        !client
            .kinds
            .lock()
            .unwrap()
            .contains(&PARTY_AUDIO_CONTROL_MESSAGE_TYPE)
    );
    h.end(&session, client).await?;
    h.finish().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opted_in_party_audio_control_syncs_mix_and_blocks_guest_host_output() -> Result<()> {
    let h = Harness::configured(10_000, 2, "guest_join=allow\n").await?;
    // Mark client 0 (`uuid = "0"`) as the running app's owner so client 0 streams as owner
    // and client 1 joins as a non-owner multiclient guest.
    h.h.current_app.lock().unwrap().as_mut().unwrap().owner = "0".into();
    let opt_in = [(LAUNCH_PARAMETER, "1")];

    // Owner launches with rlPartyAudio=1.
    let owner_launch = h.launch_with(0, false, None, &opt_in).await?;
    assert!(
        owner_launch.guest().is_none(),
        "expected client 0 to stream as session owner"
    );
    let lines = describe_control_lines(&h, &owner_launch, 10).await?;
    assert!(lines.contains("0x554c"), "missing 0x554c: {lines}");
    let (owner_session, owner_client) = h.play(&owner_launch).await?;

    until("owner receives initial PartyAudio StateSync", WAIT, || {
        !owner_client.party_audio.lock().unwrap().is_empty()
    })
    .await;
    let first = decoded_states(&owner_client)[0].clone();
    assert_eq!(first.game_gain_q15, UNITY_GAIN_Q15);
    assert_eq!(first.flags & flags::HOST_COUCH_MIRROR, 0);
    assert_eq!(first.slots.len(), 1);

    // Solo DSP bypass stays off at defaults, activates on CouchMirror, and returns to bypass off.
    let (_, owner_controls) = h.h.party_audio.register_stream(&owner_session);
    assert!(!owner_controls.is_active());
    let mut owner_seq = 0u32;
    send_party_command(
        &owner_client,
        &owner_launch,
        &mut owner_seq,
        PartyAudioCommand {
            opcode: Opcode::SetHostOutput,
            flags: flags::HOST_COUCH_MIRROR,
            revision: first.revision,
            game_gain_q15: UNITY_GAIN_Q15,
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: rubylight_protocol::party_audio::DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    until("solo CouchMirror activates DSP controls", WAIT, || {
        owner_controls.is_active()
            && decoded_states(&owner_client)
                .last()
                .is_some_and(|s| s.flags & flags::HOST_COUCH_MIRROR != 0)
    })
    .await;
    send_party_command(
        &owner_client,
        &owner_launch,
        &mut owner_seq,
        PartyAudioCommand {
            opcode: Opcode::SetHostOutput,
            flags: 0,
            revision: 0,
            game_gain_q15: UNITY_GAIN_Q15,
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: rubylight_protocol::party_audio::DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    until("solo RemoteOnly restores DSP bypass", WAIT, || {
        !owner_controls.is_active()
            && decoded_states(&owner_client)
                .last()
                .is_some_and(|s| s.flags & flags::HOST_COUCH_MIRROR == 0)
    })
    .await;

    // Owner updates own mix (game 75%, voice 150%, subtle ducking).
    send_party_command(
        &owner_client,
        &owner_launch,
        &mut owner_seq,
        PartyAudioCommand {
            opcode: Opcode::SetOwnMix,
            flags: flags::DUCKING_ENABLED,
            revision: first.revision,
            game_gain_q15: pct_to_gain_q15(75, 100),
            voice_gain_q15: pct_to_gain_q15(150, 200),
            duck_depth_q15: DUCK_SUBTLE_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    until("owner receives updated own mix StateSync", WAIT, || {
        decoded_states(&owner_client).last().is_some_and(|s| {
            s.game_gain_q15 == pct_to_gain_q15(75, 100)
                && s.voice_gain_q15 == pct_to_gain_q15(150, 200)
                && s.flags & flags::DUCKING_ENABLED != 0
        })
    })
    .await;

    // Guest joins the running game via `/resume` with `rlPartyAudio=1` (host sets `rlGuest`).
    let guest_launch = h.launch_with(1, true, None, &opt_in).await?;
    assert!(
        guest_launch.guest().is_some(),
        "expected host multiclient gate to admit client 1 as a guest"
    );
    let (guest_session, guest_client) = h.play(&guest_launch).await?;
    until("guest receives 2-slot StateSync", WAIT, || {
        decoded_states(&guest_client)
            .last()
            .is_some_and(|s| s.slots.len() == 2 && s.flags & flags::PARTY_ACTIVE != 0)
    })
    .await;

    // Guest tries to enable PC speaker mirror; must be refused and resynced as RemoteOnly.
    let mut guest_seq = 0u32;
    let before_count = guest_client.party_audio.lock().unwrap().len();
    send_party_command(
        &guest_client,
        &guest_launch,
        &mut guest_seq,
        PartyAudioCommand {
            opcode: Opcode::SetHostOutput,
            flags: flags::HOST_COUCH_MIRROR,
            revision: 0,
            game_gain_q15: UNITY_GAIN_Q15,
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: rubylight_protocol::party_audio::DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    until(
        "guest receives authoritative resync refusing mirror",
        WAIT,
        || guest_client.party_audio.lock().unwrap().len() > before_count,
    )
    .await;
    let guest_latest = decoded_states(&guest_client).last().unwrap().clone();
    assert_eq!(guest_latest.flags & flags::HOST_COUCH_MIRROR, 0);

    // Owner enables couch mirror (logical state under test fixture); both peers learn it.
    send_party_command(
        &owner_client,
        &owner_launch,
        &mut owner_seq,
        PartyAudioCommand {
            opcode: Opcode::SetHostOutput,
            flags: flags::HOST_COUCH_MIRROR,
            revision: 0,
            game_gain_q15: UNITY_GAIN_Q15,
            voice_gain_q15: UNITY_GAIN_Q15,
            duck_depth_q15: rubylight_protocol::party_audio::DUCK_OFF_Q15,
            target_pan_q15: 0,
            target_slot_id: 0,
        },
    );
    until("guest observes owner-enabled couch mirror", WAIT, || {
        decoded_states(&guest_client)
            .last()
            .is_some_and(|s| s.flags & flags::HOST_COUCH_MIRROR != 0)
    })
    .await;

    // Voice activity edge on guest's mic broadcasts live `SPEAKING | MIC_ACTIVE` to owner.
    let (guest_bus, guest_slot_id, guest_generation) =
        h.h.party_audio
            .slot_for_launch(&guest_session.launch.id)
            .expect("guest slot registered");
    h.h.party_audio
        .push_voice_pcm(guest_bus, guest_slot_id, guest_generation, &[0.5f32; 240]);
    until("owner receives live speaking StateSync", WAIT, || {
        decoded_states(&owner_client).last().is_some_and(|s| {
            s.slots.iter().any(|slot| {
                slot.slot_id == guest_slot_id
                    && slot.flags & slot_flags::MIC_ACTIVE != 0
                    && slot.flags & slot_flags::SPEAKING != 0
            })
        })
    })
    .await;

    h.rtsp(&guest_session.launch, 3, "TEARDOWN", "").await?;
    until("guest termination delivered", WAIT, || {
        guest_client
            .reason
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
    })
    .await;
    drop(guest_client);
    h.end(&owner_session, owner_client).await?;
    h.finish().await
}
