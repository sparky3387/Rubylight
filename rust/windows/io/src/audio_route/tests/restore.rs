//! Unit tests for crash-recovery journal persistence, endpoint default restoration, and format deferral.

use super::*;

fn roles_of(id: &str) -> [Option<String>; 3] {
    std::array::from_fn(|_| Some(id.into()))
}

fn endpoint(id: &str, name: &str, description: &str, adapter: &str) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        adapter: adapter.into(),
        default: false,
        virtual_sink: false,
    }
}

fn format_change(id: &str, before: Vec<u8>, applied: Vec<u8>) -> FormatChange {
    FormatChange {
        id: id.into(),
        before,
        applied,
        speakers_before: None,
        speaker_rollback_pending: false,
    }
}

fn playback_journal(
    before: [Option<String>; 3],
    applied: &str,
    format: Option<FormatChange>,
) -> Journal {
    Journal {
        before,
        applied: applied.into(),
        format,
        capture_before: Default::default(),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    }
}

fn fake_backend(playback: [Option<String>; 3], unplugged: &[&str]) -> FakeRestoreBackend {
    FakeRestoreBackend {
        playback: Mutex::new(playback),
        capture: Mutex::new(Default::default()),
        unplugged: Mutex::new(unplugged.iter().map(|id| (*id).into()).collect()),
    }
}

fn format_backend(
    playback: [Option<String>; 3],
    capture: [Option<String>; 3],
    missing: &[&str],
    unplugged: &[&str],
    current_format: Vec<u8>,
    fail_set_format: bool,
) -> FormatTrackingRestoreBackend {
    FormatTrackingRestoreBackend {
        playback: Mutex::new(playback),
        capture: Mutex::new(capture),
        missing: Mutex::new(missing.iter().map(|id| (*id).into()).collect()),
        unplugged: Mutex::new(unplugged.iter().map(|id| (*id).into()).collect()),
        current_format: Mutex::new(current_format),
        fail_set_format: Mutex::new(fail_set_format),
        format_reads: std::sync::atomic::AtomicUsize::new(0),
        set_format_calls: Mutex::new(Vec::new()),
    }
}

#[test]
fn saved_defaults_restore_attempts_every_playback_and_recording_role_despite_errors() {
    let saved = [
        [
            Some("spk-console".into()),
            Some("spk-media".into()),
            Some("spk-comms".into()),
        ],
        [
            Some("mic-console".into()),
            Some("mic-media".into()),
            Some("mic-comms".into()),
        ],
    ];
    let mut attempted = Vec::new();
    let err = restore_saved_defaults(
        &saved,
        |flow| {
            Ok(if flow == eRender {
                roles_of("steam-spk")
            } else {
                [
                    Some("steam-mic".into()),
                    Some("mic-media".into()), // unchanged: must be skipped
                    Some("steam-mic".into()),
                ]
            })
        },
        |device, role| {
            attempted.push((device.to_string(), role));
            if device == "spk-console" {
                bail!("console speaker offline");
            }
            if device == "mic-console" {
                bail!("console mic offline");
            }
            Ok(())
        },
    )
    .unwrap_err();
    // First error is retained and returned.
    assert!(err.to_string().contains("console speaker offline"), "{err}");
    // All remaining playback AND recording roles were still attempted.
    assert_eq!(
        attempted,
        vec![
            ("spk-console".into(), eConsole),
            ("spk-media".into(), eMultimedia),
            ("spk-comms".into(), eCommunications),
            ("mic-console".into(), eConsole),
            ("mic-comms".into(), eCommunications),
        ]
    );
}

#[test]
fn restore_keeps_journal_when_windows_ignores_set_default_for_unplugged_device() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let all = vec![
        endpoint(
            "{hdmi-tv}",
            "LG TV (AMD HDMI)",
            "LG TV",
            "AMD High Definition Audio",
        ),
        Endpoint {
            default: true,
            virtual_sink: true,
            ..endpoint(
                "{steam}",
                "Speakers (Steam Streaming Speakers)",
                "Speakers",
                "Steam Streaming Speakers",
            )
        },
        endpoint("{headset}", "Headphones (USB)", "Headphones", "USB Audio"),
    ];
    let journal = playback_journal(
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ],
        "{steam}",
        None,
    );
    save(dir.path(), &journal)?;

    let backend = fake_backend(roles_of("{steam}"), &["{hdmi-tv}"]);

    // First attempt while HDMI TV is powered off: Communications restores to USB
    // Headset, Console/Multimedia silently stay on Steam Streaming Speakers.
    // restore_with must fail and keep the journal pending!
    let err = restore_with(dir.path(), &all, false, &backend).unwrap_err();
    assert!(
        err.to_string().contains("kept the host audio endpoint"),
        "{err:#}"
    );
    assert!(
        has_pending_playback(dir.path()),
        "journal must remain pending until unplugged HDMI TV restores"
    );
    assert_eq!(
        *backend.playback.lock().unwrap(),
        [
            Some("{steam}".into()),
            Some("{steam}".into()),
            Some("{headset}".into()),
        ]
    );

    // TV turns back on -> retry restores Console/Multimedia and clears journal.
    backend.unplugged.lock().unwrap().clear();
    restore_with(dir.path(), &all, false, &backend)?;
    assert!(!has_pending_playback(dir.path()));
    assert_eq!(
        *backend.playback.lock().unwrap(),
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ]
    );
    Ok(())
}

#[test]
fn restore_does_not_call_set_default_for_an_absent_target() -> Result<()> {
    // The saved device is powered off, so it is not among the active endpoints at all.
    // Restore must not call SetDefaultEndpoint for it: Windows fires default-change
    // notifications for the attempt, and the watcher would retry on every debounce
    // forever, spamming device changes (#259). The journal stays pending instead.
    let dir = tempfile::tempdir()?;
    let steam = Endpoint {
        default: true,
        virtual_sink: true,
        ..endpoint(
            "{steam}",
            "Speakers (Steam Streaming Speakers)",
            "Speakers",
            "Steam Streaming Speakers",
        )
    };
    let headset = endpoint("{headset}", "Headphones (USB)", "Headphones", "USB Audio");
    let all = vec![steam.clone(), headset.clone()];
    let journal = playback_journal(
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ],
        "{steam}",
        None,
    );
    save(dir.path(), &journal)?;
    let backend = fake_backend(roles_of("{steam}"), &[]);

    let err = restore_with(dir.path(), &all, false, &backend).unwrap_err();
    assert!(
        err.to_string().contains("still waiting for its device"),
        "{err:#}"
    );
    assert!(
        has_pending_playback(dir.path()),
        "journal stays pending while the device is absent"
    );
    // The present headset role restored; the absent TV roles were never set (the fake
    // would have applied them, which is exactly the call that must not happen).
    assert_eq!(
        *backend.playback.lock().unwrap(),
        [
            Some("{steam}".into()),
            Some("{steam}".into()),
            Some("{headset}".into()),
        ]
    );

    // The TV returns: the retry restores everything and clears the journal.
    let mut all = all;
    all.push(endpoint(
        "{hdmi-tv}",
        "LG TV (AMD HDMI)",
        "LG TV",
        "AMD High Definition Audio",
    ));
    restore_with(dir.path(), &all, false, &backend)?;
    assert!(!has_pending_playback(dir.path()));
    assert_eq!(
        *backend.playback.lock().unwrap(),
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ]
    );
    Ok(())
}

#[test]
fn restore_attempts_targets_when_enumeration_came_back_empty() -> Result<()> {
    // An empty endpoint list is a failed enumeration, not proof the saved
    // device is absent: the restore must still be attempted instead of
    // blocking on a device that may well be there.
    let dir = tempfile::tempdir()?;
    let journal = playback_journal(
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ],
        "{steam}",
        None,
    );
    save(dir.path(), &journal)?;
    let backend = fake_backend(roles_of("{steam}"), &[]);

    restore_with(dir.path(), &[], false, &backend)?;
    assert!(!has_pending_playback(dir.path()));
    assert_eq!(
        *backend.playback.lock().unwrap(),
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ]
    );
    Ok(())
}

#[test]
fn restore_clears_journal_without_hijacking_when_user_manually_picks_another_speaker() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let all = vec![
        endpoint("{hdmi-tv}", "LG TV", "LG TV", "HDMI"),
        Endpoint {
            virtual_sink: true,
            ..endpoint(
                "{steam}",
                "Speakers (Steam Streaming Speakers)",
                "Speakers",
                "Steam Streaming Speakers",
            )
        },
        Endpoint {
            default: true,
            ..endpoint("{headphones}", "Headphones", "Headphones", "USB")
        },
    ];
    let journal = playback_journal(roles_of("{hdmi-tv}"), "{steam}", None);
    save(dir.path(), &journal)?;

    // User manually switched all roles away from Steam Streaming Speakers to Headphones.
    let backend = fake_backend(roles_of("{headphones}"), &[]);

    restore_with(dir.path(), &all, false, &backend)?;
    assert!(
        !has_pending_playback(dir.path()),
        "journal must clear once user chose a non-host device so TV turning on later never hijacks it"
    );
    assert_eq!(*backend.playback.lock().unwrap(), roles_of("{headphones}"));
    Ok(())
}

#[test]
fn restore_microphone_keeps_journal_when_windows_ignores_set_default() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let journal = butterpollo_media_policy::audio_defaults::MicrophoneDefaults::new(
        roles_of("{usb-mic}"),
        "{steam-mic}".into(),
        None,
    );
    butterpollo_session::state::write_json(&microphone_path(dir.path()), &Some(&journal))?;

    let current = Mutex::new(roles_of("{steam-mic}"));
    let unplugged = Mutex::new(true);

    // Unplugged USB mic: SetDefaultEndpoint returns Ok(()) but Windows keeps Steam Mic.
    let err = restore_microphone_with(
        dir.path(),
        || Ok(current.lock().unwrap().clone()),
        |id, role| {
            if !*unplugged.lock().unwrap() {
                let index = ROLES.iter().position(|r| *r == role).unwrap();
                current.lock().unwrap()[index] = Some(id.to_owned());
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("restoring the previous microphone"),
        "{err:#}"
    );
    assert!(microphone_pending(dir.path())?.is_some());

    // USB mic reconnects -> retry restores and clears journal.
    *unplugged.lock().unwrap() = false;
    restore_microphone_with(
        dir.path(),
        || Ok(current.lock().unwrap().clone()),
        |id, role| {
            let index = ROLES.iter().position(|r| *r == role).unwrap();
            current.lock().unwrap()[index] = Some(id.to_owned());
            Ok(())
        },
    )?;
    assert!(microphone_pending(dir.path())?.is_none());
    assert_eq!(*current.lock().unwrap(), roles_of("{usb-mic}"));
    Ok(())
}

#[test]
fn restore_microphone_does_not_call_set_default_for_an_absent_target() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let journal = butterpollo_media_policy::audio_defaults::MicrophoneDefaults::new(
        roles_of("{usb-mic}"),
        "{steam-mic}".into(),
        None,
    );
    butterpollo_session::state::write_json(&microphone_path(dir.path()), &Some(&journal))?;

    let steam_mic = Endpoint {
        default: true,
        ..endpoint(
            "{steam-mic}",
            "Microphone (Steam Streaming Microphone)",
            "Microphone",
            "Steam Streaming Microphone",
        )
    };
    let current = Mutex::new(roles_of("{steam-mic}"));
    let set_calls = std::sync::atomic::AtomicUsize::new(0);

    let (res, called) = restore_microphone_with_endpoints(
        dir.path(),
        std::slice::from_ref(&steam_mic),
        || Ok(current.lock().unwrap().clone()),
        |_id, _role| {
            set_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        },
    );
    let err = res.unwrap_err();
    assert!(
        format!("{err:#}").contains("still waiting for its device"),
        "{err:#}"
    );
    assert!(!called);
    assert_eq!(set_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(microphone_pending(dir.path())?.is_some());

    // Once the USB mic returns to the active capture endpoints, restore runs and clears the journal.
    let active = vec![
        steam_mic,
        endpoint("{usb-mic}", "Microphone (USB)", "Microphone", "USB Audio"),
    ];
    let (res, called) = restore_microphone_with_endpoints(
        dir.path(),
        &active,
        || Ok(current.lock().unwrap().clone()),
        |id, role| {
            set_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let index = ROLES.iter().position(|r| *r == role).unwrap();
            current.lock().unwrap()[index] = Some(id.to_owned());
            Ok(())
        },
    );
    res?;
    assert!(called);
    assert_eq!(set_calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert!(microphone_pending(dir.path())?.is_none());
    assert_eq!(*current.lock().unwrap(), roles_of("{usb-mic}"));
    Ok(())
}

#[test]
fn restore_skips_noop_format_and_clears_journal_format_on_partial_failure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let all = vec![
        endpoint("{usb-headset}", "Headset (USB)", "Headset", "USB Audio"),
        user_sink_endpoint("{vb-cable}"),
    ];
    let stereo_48k = virtual_format(2, Sample::Pcm24In32, false);
    let journal = playback_journal(
        roles_of("{usb-headset}"),
        "{vb-cable}",
        Some(format_change(
            "{vb-cable}",
            stereo_48k.clone(),
            stereo_48k.clone(),
        )),
    );
    save(dir.path(), &journal)?;

    let backend = format_backend(
        roles_of("{vb-cable}"),
        Default::default(),
        &["{usb-headset}"],
        &[],
        stereo_48k,
        false,
    );

    // Attempt 1: default restore fails with Element not found, but format is
    // already equal to `before` (before == applied) -> must skip `set_format`
    // and persist `journal.format = None` so retries never poke the endpoint.
    let err = restore_with(dir.path(), &all, false, &backend).unwrap_err();
    assert!(
        err.to_string()
            .contains("restoring the previous audio endpoint")
    );
    assert!(
        backend.set_format_calls.lock().unwrap().is_empty(),
        "no-op format restore must not call set_format"
    );
    assert_eq!(
        backend
            .format_reads
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let persisted: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert!(
        persisted.format.is_none(),
        "journal.format must be cleared on disk even when default restore fails"
    );
    assert_eq!(persisted.applied, "{vb-cable}");
    assert_eq!(persisted.before, journal.before);

    // Attempt 2: journal.format is already None -> does not even query format.
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert_eq!(
        backend
            .format_reads
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    // USB headset returns -> restores defaults and clears journal completely.
    backend.missing.lock().unwrap().clear();
    restore_with(dir.path(), &all, false, &backend)?;
    assert!(!has_pending_playback(dir.path()));
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn restore_persists_cleared_format_after_successful_set_format_and_keeps_on_set_format_error()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let all = vec![
        Endpoint {
            default: true,
            ..endpoint("{hdmi-tv}", "LG TV", "LG TV", "AMD HDMI")
        },
        user_sink_endpoint("{vb-cable}"),
        endpoint(
            "{steam-mic}",
            "Microphone (Steam Streaming Microphone)",
            "Microphone",
            "Steam Streaming Microphone",
        ),
        endpoint("{usb-mic}", "USB Mic", "Microphone", "USB Audio"),
    ];
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let surround = virtual_format(6, Sample::Float32, false);
    let journal = Journal {
        capture_before: roles_of("{usb-mic}"),
        ..playback_journal(
            roles_of("{hdmi-tv}"),
            "{vb-cable}",
            Some(format_change(
                "{vb-cable}",
                stereo.clone(),
                surround.clone(),
            )),
        )
    };
    save(dir.path(), &journal)?;

    // Playback defaults have already left `{vb-cable}`, while recording default
    // `{usb-mic}` is missing so restore still fails partially.
    let backend = format_backend(
        roles_of("{hdmi-tv}"),
        roles_of("{steam-mic}"),
        &["{usb-mic}"],
        &[],
        surround,
        true,
    );

    // Attempt 1: set_format itself fails -> journal.format stays pending for retry.
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert_eq!(backend.set_format_calls.lock().unwrap().len(), 1);
    let persisted: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert!(
        persisted.format.is_some(),
        "failed set_format must keep journal.format pending"
    );

    // Attempt 2: set_format succeeds while recording default is still missing ->
    // format is restored once and cleared on disk so later retries never touch it.
    *backend.fail_set_format.lock().unwrap() = false;
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert_eq!(backend.set_format_calls.lock().unwrap().len(), 2);
    assert_eq!(*backend.current_format.lock().unwrap(), stereo);
    let persisted: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert!(
        persisted.format.is_none(),
        "succeeded set_format must clear journal.format on disk despite partial failure"
    );

    // Attempt 3: still missing recording device -> set_format is NOT called again.
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert_eq!(backend.set_format_calls.lock().unwrap().len(), 2);
    Ok(())
}

#[test]
fn restore_retains_mix_format_on_host_owned_virtual_sink_to_avoid_teardown_stall() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let all = vec![
        endpoint("{hdmi-tv}", "LG TV", "LG TV", "AMD HDMI"),
        steam_endpoint("{steam}"),
    ];
    let stereo_44k = {
        let mut bytes = virtual_format(2, Sample::Pcm16, false);
        bytes[4..8].copy_from_slice(&44_100u32.to_le_bytes());
        bytes
    };
    let surround_48k = virtual_format(6, Sample::Float32, false);
    let journal = playback_journal(
        roles_of("{hdmi-tv}"),
        "{steam}",
        Some(format_change("{steam}", stereo_44k, surround_48k.clone())),
    );
    save(dir.path(), &journal)?;

    let backend = format_backend(
        roles_of("{steam}"),
        Default::default(),
        &[],
        &[],
        surround_48k.clone(),
        false,
    );

    // Restoring defaults back to HDMI TV must leave Steam Streaming Speakers in
    // its 48 kHz format with zero `format()` / `set_format()` calls and clear the journal.
    restore_with(dir.path(), &all, false, &backend)?;
    assert!(backend.set_format_calls.lock().unwrap().is_empty());
    assert_eq!(
        backend
            .format_reads
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(*backend.current_format.lock().unwrap(), surround_48k);
    assert!(!has_pending_playback(dir.path()));

    // Next stream launch sees the retained 48 kHz format and hits the <1 ms fast path.
    assert!(is_usable_virtual_format(&surround_48k, 6));
    Ok(())
}

#[test]
fn restore_defers_format_change_while_non_virtual_sink_remains_active_default() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let all = vec![
        endpoint("{hdmi-tv}", "LG TV", "LG TV", "AMD HDMI"),
        endpoint("{headset}", "USB Headset", "Headset", "USB Audio"),
        user_sink_endpoint("{vb-cable}"),
    ];
    let stereo = virtual_format(2, Sample::Pcm16, false);
    let surround = virtual_format(6, Sample::Float32, false);
    let journal = playback_journal(
        [
            Some("{hdmi-tv}".into()),
            Some("{hdmi-tv}".into()),
            Some("{headset}".into()),
        ],
        "{vb-cable}",
        Some(format_change(
            "{vb-cable}",
            stereo.clone(),
            surround.clone(),
        )),
    );
    save(dir.path(), &journal)?;

    // Attempt 1: HDMI TV is unplugged (Windows silently keeps Console/Multimedia
    // on `{vb-cable}` while Communications restores to `{headset}`). Because `{vb-cable}`
    // is still an active default playback role, `set_format` MUST NOT be called
    // and `journal.format` MUST stay pending on disk (#226).
    let backend = format_backend(
        roles_of("{vb-cable}"),
        Default::default(),
        &[],
        &["{hdmi-tv}"],
        surround.clone(),
        false,
    );

    let err = restore_with(dir.path(), &all, false, &backend).unwrap_err();
    assert!(
        err.to_string().contains("kept the host audio endpoint"),
        "{err:#}"
    );
    assert!(
        backend.set_format_calls.lock().unwrap().is_empty(),
        "must not call set_format while format.id is still an active default"
    );
    assert_eq!(*backend.current_format.lock().unwrap(), surround);
    let persisted: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert!(
        persisted.format.is_some(),
        "journal.format must remain pending until defaults leave format.id"
    );
    assert_eq!(persisted.format.as_ref().unwrap().before, stereo);

    // Attempt 2: HDMI TV returns and all playback roles leave `{vb-cable}` ->
    // `set_format` restores stereo once and the journal clears completely.
    backend.unplugged.lock().unwrap().clear();
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(
        *backend.set_format_calls.lock().unwrap(),
        vec![("{vb-cable}".to_owned(), stereo.clone())]
    );
    assert_eq!(*backend.current_format.lock().unwrap(), stereo);
    assert!(!has_pending_playback(dir.path()));

    // Edge case 1: no saved physical defaults (`before` empty, e.g. headless PC or
    // custom virtual sink that was already default) -> no playback default restore failed,
    // so format restore runs immediately and the journal clears instead of leaking forever.
    let headless_journal = playback_journal(
        Default::default(),
        "{vb-cable}",
        Some(format_change(
            "{vb-cable}",
            stereo.clone(),
            surround.clone(),
        )),
    );
    save(dir.path(), &headless_journal)?;
    *backend.playback.lock().unwrap() = roles_of("{vb-cable}");
    *backend.current_format.lock().unwrap() = surround.clone();
    backend.set_format_calls.lock().unwrap().clear();

    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(
        *backend.set_format_calls.lock().unwrap(),
        vec![("{vb-cable}".to_owned(), stereo.clone())]
    );
    assert_eq!(*backend.current_format.lock().unwrap(), stereo);
    assert!(!has_pending_playback(dir.path()));

    // Edge case 2: Console/Multimedia restore cleanly while Communications had no prior
    // default (`None`) -> Communications stays on `{vb-cable}`, no playback restore failed,
    // so format restore completes and the journal clears cleanly.
    let partial_journal = playback_journal(
        [Some("{hdmi-tv}".into()), Some("{hdmi-tv}".into()), None],
        "{vb-cable}",
        Some(format_change(
            "{vb-cable}",
            stereo.clone(),
            surround.clone(),
        )),
    );
    save(dir.path(), &partial_journal)?;
    *backend.playback.lock().unwrap() = roles_of("{vb-cable}");
    *backend.current_format.lock().unwrap() = surround.clone();
    backend.set_format_calls.lock().unwrap().clear();

    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(
        *backend.set_format_calls.lock().unwrap(),
        vec![("{vb-cable}".to_owned(), stereo.clone())]
    );
    assert_eq!(*backend.current_format.lock().unwrap(), stereo);
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}

#[test]
fn clear_pending_capture_before_preserves_playback_and_format_journal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // Missing journal is a clean no-op.
    clear_pending_capture_before(dir.path())?;

    let journal = Journal {
        capture_before: [Some("{mic}".into()), Some("{mic}".into()), None],
        ..playback_journal(
            [Some("{speakers}".into()), None, None],
            "{virtual}",
            Some(format_change("{virtual}", vec![1, 2], vec![3, 4])),
        )
    };
    save(dir.path(), &journal)?;
    clear_pending_capture_before(dir.path())?;
    let updated = pending(dir.path()).expect("playback journal remains pending");
    assert_eq!(updated.before, journal.before);
    assert_eq!(updated.applied, journal.applied);
    assert_eq!(
        updated
            .format
            .as_ref()
            .map(|f| (&f.id, &f.before, &f.applied)),
        journal
            .format
            .as_ref()
            .map(|f| (&f.id, &f.before, &f.applied))
    );
    assert_eq!(updated.capture_before, [None, None, None]);
    Ok(())
}

#[test]
fn restore_redisables_temporarily_reenabled_virtual_sink_after_defaults_leave_it() -> Result<()> {
    struct VisibilityRestoreBackend {
        playback: Mutex<[Option<String>; 3]>,
        unplugged: Mutex<Vec<String>>,
        visibility_calls: Mutex<Vec<(String, bool)>>,
    }
    impl RestoreBackend for VisibilityRestoreBackend {
        fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
            Ok(if flow == eRender {
                self.playback.lock().unwrap().clone()
            } else {
                Default::default()
            })
        }
        fn set_default(&self, id: &str, role: ERole) -> Result<()> {
            if self.unplugged.lock().unwrap().iter().any(|u| u == id) {
                return Ok(());
            }
            let index = ROLES.iter().position(|r| *r == role).unwrap();
            self.playback.lock().unwrap()[index] = Some(id.to_owned());
            Ok(())
        }
        fn format(&self, _id: &str) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }
        fn set_format(&self, _id: &str, _format: &[u8]) -> Result<()> {
            Ok(())
        }
        fn set_visibility(&self, id: &str, visible: bool) -> Result<()> {
            self.visibility_calls
                .lock()
                .unwrap()
                .push((id.to_owned(), visible));
            Ok(())
        }
    }

    let dir = tempfile::tempdir()?;
    let all = vec![
        endpoint(
            "{speakers}",
            "Haut-parleurs (High Definition Audio Device)",
            "Haut-parleurs",
            "High Definition Audio Device",
        ),
        steam_endpoint("{steam}"),
    ];
    let journal = Journal {
        reenabled_endpoint: Some("{steam}".into()),
        ..playback_journal(roles_of("{speakers}"), "{steam}", None)
    };
    save(dir.path(), &journal)?;

    // 1. While physical speakers are offline, playback defaults remain on `{steam}`:
    // re-disabling `{steam}` MUST be deferred so Windows keeps a working default (#322).
    let backend = VisibilityRestoreBackend {
        playback: Mutex::new(roles_of("{steam}")),
        unplugged: Mutex::new(vec!["{speakers}".into()]),
        visibility_calls: Mutex::new(Vec::new()),
    };
    assert!(restore_with(dir.path(), &all, false, &backend).is_err());
    assert!(backend.visibility_calls.lock().unwrap().is_empty());
    let persisted = pending(dir.path()).expect("journal must remain pending");
    assert_eq!(persisted.reenabled_endpoint.as_deref(), Some("{steam}"));

    // 2. Once physical speakers return and defaults move back off `{steam}`,
    // `{steam}` is re-disabled (set_visibility(false)) and the journal clears cleanly.
    backend.unplugged.lock().unwrap().clear();
    restore_with(dir.path(), &all, false, &backend)?;
    assert_eq!(
        *backend.visibility_calls.lock().unwrap(),
        vec![("{steam}".to_owned(), false)]
    );
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}
