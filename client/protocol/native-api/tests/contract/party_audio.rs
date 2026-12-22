//! Contract fixture tests for `rubylight_native_api::party_audio` (`audio.party`).

use rubylight_native_api::feature;
use rubylight_native_api::party_audio::{
    DuckingLevel, HostOutputMode, PartyAudioState, PartyAudioWrite,
};

#[test]
fn party_audio_fixture_round_trips_and_feature_name_is_stable() {
    assert_eq!(feature::AUDIO_PARTY, "audio.party");
    let state: PartyAudioState = super::round_trip("party_audio");
    assert_eq!(state.revision, 12);
    assert!(state.active);
    assert_eq!(state.caller_slot_id, 1);
    assert!(state.caller_is_owner);
    assert_eq!(state.host_output.mode, HostOutputMode::RemoteOnly);
    assert!(state.host_output.configurable);
    assert_eq!(state.own_mix.game_volume_pct, 85);
    assert_eq!(state.own_mix.voice_volume_pct, 120);
    assert_eq!(state.own_mix.ducking, DuckingLevel::Subtle);
    assert_eq!(state.slots.len(), 2);
    assert!(state.slots[0].is_self);
    assert_eq!(state.slots[1].pan, -35);
}

#[test]
fn party_audio_additive_compat_and_strict_write_rejection() {
    // Unknown enum variants decode as Unknown and unknown response fields are ignored.
    let future = r#"{
        "revision": 1,
        "active": true,
        "future_field": 99,
        "host_output": { "mode": "spatial_atmos", "configurable": false },
        "own_mix": { "game_volume_pct": 80, "voice_volume_pct": 100, "ducking": "extreme", "muted": false },
        "slots": []
    }"#;
    let decoded: PartyAudioState = serde_json::from_str(future).unwrap();
    assert_eq!(decoded.host_output.mode, HostOutputMode::Unknown);
    assert_eq!(decoded.own_mix.ducking, DuckingLevel::Unknown);

    // Request bodies reject unknown fields so typos fail loudly.
    assert!(serde_json::from_str::<PartyAudioWrite>(r#"{"unknown_key": true}"#).is_err());
    assert!(serde_json::from_str::<PartyAudioWrite>(r#"{"own_mix": {"bogus": 1}}"#).is_err());
    assert!(
        serde_json::from_str::<PartyAudioWrite>(
            r#"{"slot_updates": [{"slot_id": 2, "extra": 1}]}"#
        )
        .is_err()
    );
}
