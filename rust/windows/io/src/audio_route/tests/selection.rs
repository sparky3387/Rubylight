//! Unit tests for sink selection, physical speaker fallback, request matching, and pre-display default snapshots.

use super::*;

#[test]
fn physical_audio_fallback_warns_only_when_a_virtual_route_was_expected() {
    assert!(
        virtual_sink_warning(false, false, false)
            .unwrap()
            .contains("Sound may play on the host")
    );
    for (host, capture, virtual_sink) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        assert!(virtual_sink_warning(host, capture, virtual_sink).is_none());
    }
}

#[test]
fn streams_sharing_the_sink_get_the_most_channels_any_asked_for() {
    assert_eq!(shared_channels(&BTreeMap::new()), None);
    // A stereo phone and a 5.1 living-room PC on the same app: 5.1 for
    // both, whoever reopened capture last.
    let both = BTreeMap::from([(1, 2), (2, 6)]);
    assert_eq!(shared_channels(&both), Some(6));
    assert_eq!(shared_channels(&BTreeMap::from([(1, 2)])), Some(2));
}

#[test]
fn a_pending_restore_keeps_the_users_original_speakers() {
    let some = |id: &str| Some(id.to_owned());
    let current = [some("virtual"), some("virtual"), some("headset")];
    // Nothing pending: the current defaults are the originals.
    assert_eq!(originals(current.clone(), None, |_| false), current);
    // The last restore failed while the speakers were off: roles still on
    // the virtual sink keep the speakers; a role the user changed since
    // keeps the user's choice.
    let pending = Journal {
        before: [some("speakers"), some("speakers"), some("speakers")],
        applied: "virtual".into(),
        format: None,
        capture_before: Default::default(),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    assert_eq!(
        originals(current.clone(), Some(&pending), |_| false),
        [some("speakers"), some("speakers"), some("headset")]
    );
    assert_eq!(
        originals(
            [
                some("virtual"),
                some("virtual"),
                some("microphone-speakers")
            ],
            Some(&Journal {
                before: [some("speakers"), some("speakers"), some("headset")],
                ..pending.clone()
            }),
            |id| id == "microphone-speakers",
        ),
        [some("speakers"), some("speakers"), some("headset")]
    );
    // A capture-only journal sets no defaults.
    let capture_only = Journal {
        applied: String::new(),
        ..pending
    };
    assert_eq!(
        originals(current.clone(), Some(&capture_only), |_| false),
        current
    );
}

#[test]
fn sinks_match_by_id_name_description_or_adapter() {
    let endpoint = |id: &str, name: &str, description: &str, adapter: &str| Endpoint {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        adapter: adapter.into(),
        default: false,
        virtual_sink: false,
    };
    let endpoints = [
        endpoint("{a}", "Speakers (Realtek)", "Speakers", "Realtek(R) Audio"),
        endpoint(
            "{b}",
            "Speakers (Steam Streaming Speakers)",
            "Speakers",
            "Steam Streaming Speakers",
        ),
    ];
    let id = |name: &str| find(&endpoints, name).map(|e| e.id.as_str());
    assert_eq!(id("{B}"), Some("{b}"));
    assert_eq!(id("speakers (realtek)"), Some("{a}"));
    assert_eq!(id("Steam Streaming Speakers"), Some("{b}"));
    // A shared description picks the first endpoint, as Vibepollo does.
    assert_eq!(id("Speakers"), Some("{a}"));
    assert_eq!(id("Headphones"), None);
}

#[test]
fn physical_speaker_selection_excludes_host_owned_virtual_endpoints() {
    let ep = |id: &str, name: &str, adapter: &str, default: bool, virtual_sink: bool| Endpoint {
        id: id.into(),
        name: name.into(),
        description: "Speakers".into(),
        adapter: adapter.into(),
        default,
        virtual_sink,
    };
    let endpoints = [
        ep(
            "{steam}",
            "Speakers (Steam Streaming Speakers)",
            "Steam Streaming Speakers",
            true,
            true,
        ),
        ep(
            "{steam-mic}",
            "Speakers (Steam Streaming Microphone)",
            "Steam Streaming Microphone",
            false,
            false,
        ),
        ep("{realtek}", "Speakers (Realtek)", "Realtek", false, false),
    ];
    let before = [Some("{steam}".into()), Some("{realtek}".into()), None];
    assert_eq!(
        select_physical_speaker(&endpoints, &before).map(|e| e.id.as_str()),
        Some("{realtek}")
    );
    // Only virtual endpoints -> None.
    assert!(select_physical_speaker(&endpoints[..2], &before).is_none());
    // Headless fallback picks virtual sink when no console default exists.
    let headless = [ep(
        "{steam}",
        "Speakers (Steam Streaming Speakers)",
        "Steam Streaming Speakers",
        false,
        true,
    )];
    assert_eq!(
        select_fallback_default(&headless).map(|e| e.id.as_str()),
        Some("{steam}")
    );
}

#[test]
fn verify_active_sink_detects_vanished_virtual_sink_and_tracks_default_fallback() -> Result<()> {
    let ep = |id: &str, default: bool, virtual_sink: bool| Endpoint {
        id: id.into(),
        name: id.into(),
        description: "Speakers".into(),
        adapter: "Adapter".into(),
        default,
        virtual_sink,
    };
    let available = [ep("{phys}", true, false)];
    // Vanished virtual sink fails visibly instead of streaming silence forever.
    assert!(verify_active_sink(&available, "{virtual}", true, true, false).is_err());
    // Non-virtual auto-capture follows current active default.
    assert_eq!(
        verify_active_sink(&available, "{old-phys}", false, true, false)?,
        "{phys}"
    );
    // Present virtual sink stays selected.
    let with_virtual = [ep("{phys}", false, false), ep("{virtual}", true, true)];
    assert_eq!(
        verify_active_sink(&with_virtual, "{virtual}", true, true, false)?,
        "{virtual}"
    );
    Ok(())
}

#[test]
fn redirects_to_virtual_sink_requires_live_non_capture_only_distinct_virtual_sink() {
    let dir = Path::new("C:\\ProgramData\\Butterpollo\\config");
    let other_dir = Path::new("C:\\ProgramData\\Other\\config");
    let make = |directory: &Path, sink: &str, virtual_sink: bool, owns_journal: bool| Active {
        directory: directory.into(),
        sink: sink.into(),
        virtual_sink,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal,
        users: 1,
        channels: BTreeMap::new(),
    };

    // No active route (e.g. audio_capture_mode = "game" or stream idle).
    assert!(!is_redirected_virtual_sink(None, dir, "{phys}"));
    // Physical playback route (hostAudio=1 or no virtual sink installed).
    assert!(!is_redirected_virtual_sink(
        Some(&make(dir, "{phys}", false, true)),
        dir,
        "{phys}"
    ));
    // Capture-only route never redirects Windows defaults away from physical speakers.
    assert!(!is_redirected_virtual_sink(
        Some(&make(dir, "{virtual}", true, false)),
        dir,
        "{phys}"
    ));
    // Virtual sink matching the target physical endpoint (case-insensitive) would feedback-loop.
    assert!(!is_redirected_virtual_sink(
        Some(&make(dir, "{PHYS}", true, true)),
        dir,
        "{phys}"
    ));
    // Different host config directory.
    assert!(!is_redirected_virtual_sink(
        Some(&make(other_dir, "{virtual}", true, true)),
        dir,
        "{phys}"
    ));
    // Live redirected virtual sink distinct from physical speakers.
    assert!(is_redirected_virtual_sink(
        Some(&make(dir, "{virtual}", true, true)),
        dir,
        "{phys}"
    ));
}

#[test]
fn select_acquire_sink_ignores_virtual_sink_when_host_audio_enabled() -> Result<()> {
    let ep = |id: &str, name: &str, default: bool, virtual_sink: bool| Endpoint {
        id: id.into(),
        name: name.into(),
        description: name.into(),
        adapter: "Adapter".into(),
        default,
        virtual_sink,
    };
    let endpoints = [
        ep("{phys}", "PC Speakers", true, false),
        ep("{avr}", "HDMI AVR", false, false),
        ep("{virt}", "Steam Streaming Speakers", false, true),
    ];

    let none: [Option<String>; 3] = Default::default();
    // Global virtual_sink set, host_audio = true, no audio_sink -> PC default speakers, managed_virtual = false.
    let cfg = Config::parse("virtual_sink = Steam Streaming Speakers\n")?;
    let (selected, _default, managed_virtual) =
        select_acquire_sink(&endpoints, &cfg, true, false, &none)?;
    assert_eq!(selected.id, "{phys}");
    assert!(!managed_virtual);

    // Global virtual_sink set + audio_sink set, host_audio = true -> audio_sink (PC AVR), managed_virtual = false.
    let cfg = Config::parse("virtual_sink = Steam Streaming Speakers\naudio_sink = HDMI AVR\n")?;
    let (selected, _default, managed_virtual) =
        select_acquire_sink(&endpoints, &cfg, true, false, &none)?;
    assert_eq!(selected.id, "{avr}");
    assert!(!managed_virtual);

    // Same config with host_audio = false -> virtual_sink, managed_virtual = true.
    let (selected, _default, managed_virtual) =
        select_acquire_sink(&endpoints, &cfg, false, false, &none)?;
    assert_eq!(selected.id, "{virt}");
    assert!(managed_virtual);

    // host_audio = true when Windows default was left on Steam Streaming Speakers ->
    // pick the saved pre-stream physical speaker (or any physical speaker), not the silent virtual sink.
    let stuck_endpoints = [
        ep("{phys}", "PC Speakers", false, false),
        ep("{avr}", "HDMI AVR", false, false),
        ep("{virt}", "Steam Streaming Speakers", true, true),
    ];
    let cfg = Config::parse("virtual_sink = Steam Streaming Speakers\n")?;
    let before = [Some("{avr}".into()), None, None];
    let (selected, _default, managed_virtual) =
        select_acquire_sink(&stuck_endpoints, &cfg, true, false, &before)?;
    assert_eq!(selected.id, "{avr}");
    assert!(!managed_virtual);

    let (selected, _default, managed_virtual) =
        select_acquire_sink(&stuck_endpoints, &cfg, true, false, &none)?;
    assert_eq!(selected.id, "{phys}");
    assert!(!managed_virtual);

    // host_audio = true also allows audio_sink_capture_only even when global virtual_sink is set.
    let capture_only_cfg = Config::parse(
        "virtual_sink = Steam Streaming Speakers\naudio_sink = HDMI AVR\naudio_sink_capture_only = true\n",
    )?;
    assert!(!desired_capture_only(&capture_only_cfg, false));
    assert!(desired_capture_only(&capture_only_cfg, true));
    Ok(())
}

#[test]
fn route_matches_request_detects_host_audio_and_sink_changes_for_resume() -> Result<()> {
    let dir = Path::new("C:\\ProgramData\\Butterpollo\\config");
    let virtual_route = Route {
        sink: "{virt}".into(),
        directory: dir.into(),
        keep_default: true,
        capture_only: false,
        virtual_sink: true,
        host_audio: false,
        requested_sink: "Steam Streaming Speakers".into(),
        id: DETACHED,
    };
    let same = Config::parse("virtual_sink = Steam Streaming Speakers\n")?;
    assert!(virtual_route.matches_request(&same, false));
    // Resuming on a device with play_audio_on_pc / host_audio = true does NOT match.
    assert!(!virtual_route.matches_request(&same, true));
    // Changing virtual_sink does NOT match.
    let other_virt = Config::parse("virtual_sink = VB-Cable\n")?;
    assert!(!virtual_route.matches_request(&other_virt, false));

    let host_route = Route {
        sink: "{phys}".into(),
        directory: dir.into(),
        keep_default: true,
        capture_only: false,
        virtual_sink: false,
        host_audio: true,
        requested_sink: String::new(),
        id: DETACHED,
    };
    assert!(host_route.matches_request(&same, true));
    assert!(!host_route.matches_request(&same, false));
    let with_audio_sink =
        Config::parse("virtual_sink = Steam Streaming Speakers\naudio_sink = HDMI AVR\n")?;
    assert!(!host_route.matches_request(&with_audio_sink, true));
    Ok(())
}

#[test]
fn pre_display_snapshot_preserves_hdmi_default_when_exclusive_display_falls_back_to_steam() {
    let all = vec![
        Endpoint {
            id: "{hdmi-lg}".into(),
            name: "LG ULTRAGEAR+".into(),
            description: "LG ULTRAGEAR+".into(),
            adapter: "NVIDIA High Definition Audio".into(),
            default: false,
            virtual_sink: false,
        },
        Endpoint {
            id: "{dualsense}".into(),
            name: "Wireless Controller".into(),
            description: "DualSense".into(),
            adapter: "USB Audio".into(),
            default: false,
            virtual_sink: false,
        },
        steam_endpoint("{steam}"),
    ];
    // Before display preparation, HDMI monitor was default on all 3 roles.
    let pre = snapshot_defaults(
        [
            Some("{hdmi-lg}".into()),
            Some("{hdmi-lg}".into()),
            Some("{hdmi-lg}".into()),
        ],
        None,
        &all,
        None,
    );
    // Exclusive virtual display turned off the HDMI monitor, so Windows fell
    // Console + Multimedia back to Steam Streaming Speakers and Communications
    // to another device before Route::acquire ran (#217). `snapshot_defaults`
    // alone would copy the surviving non-host role (`{dualsense}`) across all
    // roles, or leave all three empty when every role fell back to Steam.
    let after_display = snapshot_defaults(
        [
            Some("{steam}".into()),
            Some("{steam}".into()),
            Some("{dualsense}".into()),
        ],
        None,
        &all,
        None,
    );
    assert_eq!(
        after_display,
        [
            Some("{dualsense}".into()),
            Some("{dualsense}".into()),
            Some("{dualsense}".into()),
        ]
    );
    let after_all_steam = snapshot_defaults(
        [
            Some("{steam}".into()),
            Some("{steam}".into()),
            Some("{steam}".into()),
        ],
        None,
        &all,
        None,
    );
    assert_eq!(after_all_steam, [None, None, None]);

    let merged = prefer_pre_display(after_display, Some(&pre));
    assert_eq!(
        merged,
        [
            Some("{hdmi-lg}".into()),
            Some("{hdmi-lg}".into()),
            Some("{hdmi-lg}".into()),
        ]
    );
    assert_eq!(
        prefer_pre_display(after_all_steam, Some(&pre)),
        [
            Some("{hdmi-lg}".into()),
            Some("{hdmi-lg}".into()),
            Some("{hdmi-lg}".into()),
        ]
    );

    // Roles that were empty before display preparation still keep current non-host defaults.
    let partial_pre = [Some("{hdmi-lg}".into()), None, None];
    let merged_partial =
        prefer_pre_display([None, Some("{dualsense}".into()), None], Some(&partial_pre));
    assert_eq!(
        merged_partial,
        [Some("{hdmi-lg}".into()), Some("{dualsense}".into()), None]
    );
}
