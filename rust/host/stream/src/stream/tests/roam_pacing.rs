//! Unit tests for roaming pacing, FEC restoration, and control socket restart backoff.

use super::super::*;
use crate::state::test_support::Fixture;

#[test]
fn restart_on_new_path_reconfigures_pacing_for_lan_and_wan_roaming() {
    let f = Fixture::new();
    let config = Config::default();
    let client = f.client(u32::MAX);
    let s = f.session(client, Role::Stream);

    // Start on LAN (wired stock client): automatic pacing off, keyframe-loss pacing on.
    s.roamed("192.168.1.50".parse().unwrap(), Instant::now());
    restart_on_new_path(&s, &config);
    assert!(!s.automatic_pacing_enabled());
    assert!(s.keyframe_loss.lock().unwrap().enabled());

    // Roam to WAN (unknown link): automatic pacing on, keyframe-loss pacing off.
    s.roamed("203.0.113.10".parse().unwrap(), Instant::now());
    restart_on_new_path(&s, &config);
    assert!(s.automatic_pacing_enabled());
    assert!(!s.keyframe_loss.lock().unwrap().enabled());

    // Roam back to LAN: automatic pacing turns back off and keyframe-loss pacing restores.
    s.roamed("192.168.1.50".parse().unwrap(), Instant::now());
    restart_on_new_path(&s, &config);
    assert!(!s.automatic_pacing_enabled());
    assert!(s.keyframe_loss.lock().unwrap().enabled());
}

#[test]
fn restart_on_new_path_restores_the_configured_fec_share_after_roam() {
    let f = Fixture::new();
    let client = f.client(u32::MAX);
    let wired_session = |link_mbps| {
        let mut launch = f.launch(client.clone(), Role::Stream);
        launch.peer = "192.168.1.50".parse().unwrap();
        Session::new(
            launch,
            butterpollo_media_policy::rtsp::Negotiated {
                codec: 1,
                pyrowave_client_link_mbps: link_mbps,
                ..Default::default()
            },
        )
    };

    // A measured wired client with no explicit `fec_percentage` starts
    // at the wired-LAN default: 10 % ordinary frames, 20 % recovery
    // floor (the configured default share).
    let config = Config::default();
    let s = wired_session(1000);
    configure_video_fec_on_route(&s, &config, |_| false).unwrap();
    assert_eq!(s.fec_percent(), 20);
    let s = wired_session(1000);
    configure_video_fec_on_route(&s, &config, |_| true).unwrap();
    assert_eq!(s.client_link_mbps(), 1000);
    assert_eq!(s.fec_percent(), 10);
    assert_eq!(s.fec_ceiling(), 20);
    assert_eq!(s.frame_fec_percent(false), 10);
    assert_eq!(s.frame_fec_percent(true), 20);

    // Roaming invalidates the hint (`client_link_mbps` is 0 after a
    // roam): the lowered share must lapse back to the configured one on
    // the new path, not ride along until the next stream.
    s.roamed("203.0.113.10".parse().unwrap(), Instant::now());
    assert_eq!(s.client_link_mbps(), 0);
    restart_on_new_path(&s, &config);
    assert_eq!(s.fec_percent(), 20);
    assert_eq!(s.frame_fec_percent(false), 20);
    assert_eq!(s.frame_fec_percent(true), 20);

    // An explicit `fec_percentage` is a user setting, not the wired
    // default: it stands before and after the roam.
    let mut explicit = Config::default();
    explicit.values.insert("fec_percentage".into(), "30".into());
    let s = wired_session(1000);
    configure_video_fec_on_route(&s, &explicit, |_| panic!("explicit share takes priority"))
        .unwrap();
    assert_eq!(s.fec_percent(), 30);
    assert_eq!(s.fec_ceiling(), 30);
    s.roamed("203.0.113.10".parse().unwrap(), Instant::now());
    restart_on_new_path(&s, &explicit);
    assert_eq!(s.fec_percent(), 30);
    assert_eq!(s.frame_fec_percent(false), 30);
}

#[test]
fn control_restart_backs_off_only_for_persistent_bind_failures() {
    // Transient drops keep the fast one-second restart at any count.
    assert_eq!(control_restart_delay(false, 1), Duration::from_secs(1));
    assert_eq!(control_restart_delay(false, 50), Duration::from_secs(1));
    // Bind failures double to the one-minute cap.
    let delays: Vec<_> = (1..=8)
        .map(|n| control_restart_delay(true, n).as_secs())
        .collect();
    assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
}

#[test]
fn control_bind_failure_is_recognized_through_the_anyhow_chain() {
    for code in [10048, 10049, 98, 99] {
        let error = anyhow::Error::from(std::io::Error::from_raw_os_error(code))
            .context("binding the control socket");
        assert!(control_bind_failed(&error), "{code}");
    }
    let refused = anyhow::Error::from(std::io::Error::from_raw_os_error(10061));
    assert!(!control_bind_failed(&refused));
    assert!(!control_bind_failed(&anyhow::anyhow!("worker stopped")));
}
