//! `POST /session/continue-here` move lifecycle, permissions, racing presses, and display grace tests.
use super::*;

#[tokio::test]
async fn the_stream_moves_and_the_game_and_its_display_stay() {
    let s = Setup::new();
    let phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "Living room TV", ALL);
    let before = session_of(&s, &tv_connection).await;
    let playing = before.playing_on.expect("the TV sees who plays");
    assert_eq!(playing.device, s.client.name);
    assert_eq!(
        before.owner,
        rubylight_native_api::session::Owner::OtherDevice
    );

    let reply = press(&s, &tv_connection).await.session();
    assert!(phone.stopping(), "the phone's stream ends");
    assert!(reply.moved_to.is_none());
    assert!(s.game_running(), "the game keeps running");
    assert_eq!(
        s.displays(),
        1,
        "the phone's display stays until the TV's stream runs"
    );
    assert_eq!(
        game_owner(&s),
        tv.uuid,
        "the phone's recovery finds no game of its own"
    );

    let moved = s.get("/session").await.session();
    assert_eq!(moved.moved_to.expect("the note").device, "Living room TV");
    assert_eq!(
        moved.playing_on.expect("the phone can take it back").device,
        "Living room TV"
    );

    // The TV's own stream settles it, and the phone's display goes without the grace period.
    let tv_stream = s.stream_as(tv.clone());
    drop_stream(&s, phone);
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 0);
    assert!(s.game_running());
    assert!(!s.host().claim_live());
    let streaming = session_of(&s, &tv_connection).await;
    assert_eq!(streaming.owner, rubylight_native_api::session::Owner::You);
    assert!(streaming.playing_on.is_none());
    assert_eq!(s.state(), SessionState::Streaming);
    drop(tv_stream);
}

/// The game closes after the TV's stream arrived but before a housekeeping tick settled the
/// move: closing it settles the move first, so the game counts as the TV's (its settings files
/// are saved for the TV) and the phone's kept display goes.
#[tokio::test]
async fn a_game_closed_before_the_next_tick_settles_the_move_its_stream_completed() {
    let s = Setup::new();
    let phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "Living room TV", ALL);
    press(&s, &tv_connection).await.session();
    let tv_stream = s.stream_as(tv.clone());
    drop_stream(&s, phone);
    assert!(s.host().claim_live(), "no tick has settled the move yet");
    // The TV's stream worker leaves `active` once it sees the stop.
    let worker = std::thread::spawn({
        let (stream, host) = (tv_stream.clone(), s.host().clone());
        move || {
            while !stream.stopping() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let id = stream.launch.id.clone();
            host.sessions.lock().unwrap().active.remove(&id);
        }
    });
    // The TV quits the game (WebRTC's stop-host-session, as Moonlight's /cancel).
    assert_eq!(
        butterpollo_stream::nvhttp::stop_streams(s.host(), Some(tv.uuid.as_str())),
        butterpollo_stream::nvhttp::StopStreams::Stopped
    );
    worker.join().unwrap();
    assert!(!s.game_running());
    assert!(
        s.host()
            .moves
            .displays_to_release()
            .contains(&s.client.uuid),
        "the move was settled while the TV's stream still ran"
    );
    drop(tv_stream);
}

#[tokio::test]
async fn the_note_lasts_about_two_minutes_and_its_own_press_clears_it() {
    let s = Setup::new();
    let _phone = s.streaming();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    assert!(s.get("/session").await.session().moved_to.is_some());
    s.host().moves.expire_notes();
    assert!(s.get("/session").await.session().moved_to.is_none());

    let s = Setup::new();
    let _phone = s.streaming();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    assert!(s.get("/session").await.session().moved_to.is_some());
    s.host().moves.expire_claim();
    s.host().settle_move();
    assert!(
        s.get("/session").await.session().moved_to.is_none(),
        "the TV never came, so the stream did not move"
    );

    // The phone's own press, once the TV's is over and with a newer note of its own.
    let (laptop, laptop_connection) = device(&s, "laptop", "Laptop", ALL);
    press(&s, &laptop_connection).await.session();
    let laptop = s.stream_as(laptop);
    s.host().settle_move();
    assert!(!s.host().claim_live());
    assert!(s.get("/session").await.session().moved_to.is_some());
    press(&s, &s.connection).await.session();
    assert!(
        s.get("/session").await.session().moved_to.is_none(),
        "the phone asked for the game itself"
    );
    drop(laptop);
}

#[tokio::test]
async fn a_caller_without_view_and_launch_is_refused_and_changes_nothing() {
    for (uuid, perm, code) in [
        ("view", VIEW_BIT, "permission_required"),
        ("launch", LAUNCH, "permission_required"),
        ("list", LIST, "permission_required"),
        ("list-launch", LIST | LAUNCH, "permission_required"),
        // No permission at all reads as a device that is turned off.
        ("none", 0, "not_paired"),
    ] {
        let s = Setup::new();
        let phone = s.streaming();
        let (_, connection) = device(&s, uuid, "Refused", perm);
        press(&s, &connection).await.assert_error(403, code);
        assert!(!phone.stopping(), "{uuid}");
        assert_eq!(game_owner(&s), s.client.uuid, "{uuid}");
        assert!(
            s.get("/session").await.session().moved_to.is_none(),
            "{uuid}"
        );
        assert!(!s.host().claim_live(), "{uuid}");
    }
}

#[tokio::test]
async fn a_device_without_list_or_view_does_not_learn_the_name() {
    let s = Setup::new();
    let _phone = s.streaming();
    let (_, launch_only) = device(&s, "launch", "Launch only", LAUNCH);
    assert!(session_of(&s, &launch_only).await.playing_on.is_none());
    let (_, list_only) = device(&s, "list", "List only", LIST);
    assert!(session_of(&s, &list_only).await.playing_on.is_some());
}

#[tokio::test]
async fn a_device_without_list_or_view_learns_that_it_moved_but_not_where() {
    for (perm, named) in [(LAUNCH, false), (LIST, true), (VIEW_BIT, true)] {
        let s = Setup::with(perm);
        let _phone = s.streaming();
        let (_, tv_connection) = device(&s, "tv", "Living room TV", ALL);
        press(&s, &tv_connection).await.session();
        let moved = s.get("/session").await.session().moved_to;
        let moved = moved.expect("it must stop recovering either way");
        assert_eq!(moved.device, if named { "Living room TV" } else { "" });
        assert!(moved.since_unix_ms > 0);
    }
}

#[tokio::test]
async fn co_op_background_input_only_and_monitor_sessions_are_untouched() {
    let s = Setup::new();
    let phone = s.streaming();
    let (guest, _) = device(&s, "guest", "Guest", ALL);
    let mut coop = s.f.launch(guest.clone(), Role::Stream);
    coop.nucleus = Some(Seat {
        session: 1,
        slot: 0,
    });
    let coop = running(&s, coop);
    let mut background = s.f.launch(guest.clone(), Role::Stream);
    background.background = Some(true);
    let background = running(&s, background);
    let input = s.f.session(guest.clone(), Role::InputOnly);
    let monitor = s.f.session(guest, Role::RemoteMonitor);
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    let own = s.f.session(tv, Role::InputOnly);

    press(&s, &tv_connection).await.session();
    assert!(phone.stopping());
    for session in [&coop, &background, &input, &monitor, &own] {
        assert!(!session.stopping(), "{:?}", session.launch.role);
    }
    assert!(
        s.host().moves.note_for("guest").is_none(),
        "nothing moved away from the co-op player"
    );
}

#[tokio::test]
async fn only_a_device_that_loses_a_stream_or_a_display_reads_that_it_moved() {
    // The game's owner left long ago, and the session's owner is a co-op player.
    let s = Setup::new();
    s.run_game();
    let (guest, _) = device(&s, "guest", "Guest", ALL);
    let mut coop = s.f.launch(guest, Role::Stream);
    coop.nucleus = Some(Seat {
        session: 1,
        slot: 0,
    });
    let coop = running(&s, coop);
    assert_eq!(
        s.host().session_snapshot().owner.as_deref(),
        Some("guest"),
        "the machine names the co-op player"
    );
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    assert!(!coop.stopping());
    assert_eq!(game_owner(&s), tv.uuid);
    assert!(s.host().moves.note_for("guest").is_none());
    assert!(s.host().moves.note_for(&s.client.uuid).is_none());
    // The game still goes back to its owner when the TV does not come.
    s.host().moves.expire_claim();
    s.host().settle_move();
    assert_eq!(game_owner(&s), s.client.uuid);
}

#[tokio::test]
async fn a_co_op_or_background_game_is_not_taken() {
    let s = Setup::new();
    let (guest, _) = device(&s, "guest", "Guest", ALL);
    let mut coop = s.f.launch(guest, Role::Stream);
    coop.nucleus = Some(Seat {
        session: 1,
        slot: 0,
    });
    let coop = running(&s, coop);
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    assert!(session_of(&s, &tv_connection).await.playing_on.is_none());
    press(&s, &tv_connection)
        .await
        .assert_error(409, "no_session");
    assert!(!coop.stopping());

    s.run_game();
    s.host()
        .current_app
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .background = true;
    assert!(session_of(&s, &tv_connection).await.playing_on.is_none());
    press(&s, &tv_connection)
        .await
        .assert_error(409, "no_session");
    assert_eq!(game_owner(&s), s.client.uuid);
    assert!(!coop.stopping());
}

#[tokio::test]
async fn a_console_launched_game_reports_playing_on_to_other_devices() {
    let s = Setup::new();
    s.run_game();
    // Simulate a game launched from the Console (owner == "", no active stream).
    s.host()
        .current_app
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .owner
        .clear();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    let playing = session_of(&s, &tv_connection)
        .await
        .playing_on
        .expect("a console-launched game advertises playing_on so Nightjar offers Join");
    assert!(!playing.device.is_empty());
}

#[tokio::test]
async fn a_stream_that_ended_in_the_meantime_is_no_failure() {
    let s = Setup::new();
    let phone = s.streaming();
    phone.stop();
    drop_stream(&s, phone);
    assert_eq!(s.state(), SessionState::Suspended);
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    assert!(session_of(&s, &tv_connection).await.playing_on.is_some());
    press(&s, &tv_connection).await.session();
    assert!(s.game_running());
    assert_eq!(game_owner(&s), tv.uuid);
    assert!(s.get("/session").await.session().moved_to.is_some());
}

#[tokio::test]
async fn with_no_game_left_the_press_fails_and_says_so() {
    let s = Setup::new();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection)
        .await
        .assert_error(409, "no_session");
    assert!(!s.host().claim_live());
}

#[tokio::test]
async fn of_two_devices_pressing_at_once_the_first_wins() {
    let s = Setup::new();
    let phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    let (laptop, laptop_connection) = device(&s, "laptop", "Laptop", ALL);
    let (first, second) = tokio::join!(press(&s, &tv_connection), press(&s, &laptop_connection));
    assert!(phone.stopping());
    let (winner, loser, loser_connection) = if first.status == StatusCode::OK {
        second.assert_error(409, "session_busy");
        (tv, laptop, laptop_connection)
    } else {
        first.assert_error(409, "session_busy");
        second.session();
        (laptop, tv, tv_connection)
    };
    assert_eq!(game_owner(&s), winner.uuid);
    assert!(session_of(&s, &loser_connection).await.moved_to.is_none());
    // The loser still waits.
    press(&s, &loser_connection)
        .await
        .assert_error(409, "session_busy");
    assert_eq!(game_owner(&s), winner.uuid);
    // Once the winner streams, a later press is a new move, and it ends the winner's stream.
    detach_stream(&s, &phone);
    let stream = s.stream_as(winner.clone());
    s.host().reap_paused_display();
    press(&s, &loser_connection).await.session();
    assert!(stream.stopping());
    assert_eq!(game_owner(&s), loser.uuid);
}

#[tokio::test]
async fn a_second_press_by_the_winner_does_not_make_it_the_previous_owner() {
    let s = Setup::new();
    let _phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    press(&s, &tv_connection).await.session();
    assert_eq!(game_owner(&s), tv.uuid);
    assert!(s.host().claim_live());
    assert!(
        s.get("/session").await.session().moved_to.is_some(),
        "the phone's note stays"
    );
    s.host().moves.expire_claim();
    s.host().settle_move();
    assert_eq!(
        game_owner(&s),
        s.client.uuid,
        "the game goes back to the phone, not to a device that never streamed"
    );
}

#[tokio::test]
async fn a_press_whose_own_launch_would_be_refused_changes_nothing() {
    let s = Setup::new();
    let phone = s.streaming();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    s.host().config.write().unwrap().values.insert(
        butterpollo_session::background::SETTING.into(),
        "true".into(),
    );
    press(&s, &tv_connection)
        .await
        .assert_error(409, "host_in_use");
    assert!(!phone.stopping());
    assert_eq!(game_owner(&s), s.client.uuid);
    assert!(!s.host().claim_live());
    assert!(s.get("/session").await.session().moved_to.is_none());
}

#[tokio::test]
async fn a_failed_launch_ends_the_press_at_once() {
    let s = Setup::new();
    let phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    assert!(phone.stopping());
    drop_stream(&s, phone);
    // An app the host does not have: the launch is refused like any other that fails.
    let refused = launch_webrtc(
        s.host(),
        WebRtcLaunch {
            client: tv.clone(),
            peer: std::net::Ipv4Addr::LOCALHOST.into(),
            this_pc: false,
            guest_room: false,
            output: None,
            app_id: 999_999,
            width: 1280,
            height: 720,
            fps: 60,
            hdr: false,
        },
    );
    assert_eq!(refused.err(), Some(WebRtcLaunchError::InvalidApplication));
    assert!(!s.host().claim_live(), "no need to wait out the 15 s");
    assert_eq!(game_owner(&s), s.client.uuid);
    assert!(s.get("/session").await.session().moved_to.is_none());
    assert!(s.game_running());
    assert_eq!(s.displays(), 1, "the phone can come back to its display");
}

#[tokio::test]
async fn another_devices_failed_launch_leaves_the_press_alone() {
    let s = Setup::new();
    let _phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    s.host().launch_failed(&s.client.uuid);
    assert!(s.host().claim_live());
    // Nor does the device's own failure while an earlier launch of it can still connect.
    let pending = s.f.launch(tv.clone(), Role::Stream);
    let canceled = s.host().sessions.lock().unwrap().queue(pending).unwrap();
    drop(canceled);
    s.host().launch_failed(&tv.uuid);
    assert!(s.host().claim_live());
}

#[tokio::test]
async fn an_exclusive_layouts_short_grace_does_not_take_the_display_during_a_press() {
    let s = Setup::new();
    s.run_game();
    s.host()
        .config
        .write()
        .unwrap()
        .values
        .insert("dd_config_revert_delay".into(), "0".into());
    let config = s.host().config.read().unwrap().clone();
    let display = butterpollo_stream::display_session::test_support::retained_exclusive_display(
        s.host(),
        &config,
    );
    s.host()
        .app_display
        .lock()
        .unwrap()
        .insert(s.client.uuid.clone(), (display, None));
    let phone = s.stream_as(s.client.clone());
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    drop_stream(&s, phone);
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 1, "it stays until the TV's stream runs");
    assert_eq!(s.state(), SessionState::Suspended);
    // The TV's stream runs: it goes right away.
    let stream = s.stream_as(tv);
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 0);
    drop(stream);
}

#[tokio::test]
async fn after_a_failed_press_the_grace_of_the_kept_display_applies_again() {
    let s = Setup::new();
    let phone = s.streaming();
    s.host()
        .config
        .write()
        .unwrap()
        .values
        .insert("dd_config_revert_delay".into(), "0".into());
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    drop_stream(&s, phone);
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 1);
    s.host().moves.expire_claim();
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 0);
    assert!(s.game_running());
}

#[tokio::test]
async fn a_stream_that_arrives_after_the_press_expired_still_releases_the_display() {
    let (s, tv) = pressed_with_kept_display().await;
    s.host().moves.expire_claim();
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 1);
    let stream = s.stream_as(tv);
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 0, "the late stream ends the wait");
    assert!(s.game_running());
    drop(stream);

    // The device the press displaced came back in the meantime: its display stays its own.
    let (s, tv) = pressed_with_kept_display().await;
    s.host().moves.expire_claim();
    s.host().settle_move();
    s.host().moves.forget(&s.client.uuid);
    let stream = s.stream_as(tv);
    s.host().reap_paused_display();
    assert_eq!(s.displays(), 1);
    drop(stream);
}

#[tokio::test]
async fn a_press_is_tied_to_its_game() {
    let s = Setup::new();
    let _phone = s.streaming();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    assert!(s.host().claim_live());
    // Another game runs now: the press and what it said are over, for the first to ask.
    s.run_game();
    assert!(s.get("/session").await.session().moved_to.is_none());
    assert!(!s.host().claim_live());
    assert_eq!(game_owner(&s), s.client.uuid);
    // So is it when the game is gone.
    let s = Setup::new();
    let _phone = s.streaming();
    let (_, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    *s.host().current_app.lock().unwrap() = None;
    assert!(s.get("/session").await.session().moved_to.is_none());
    assert!(!s.host().claim_live());
}

#[tokio::test]
async fn the_note_of_a_move_that_happened_ends_with_its_game() {
    let s = Setup::new();
    let _phone = s.streaming();
    let (tv, tv_connection) = device(&s, "tv", "TV", ALL);
    press(&s, &tv_connection).await.session();
    let _tv = s.stream_as(tv);
    s.host().settle_move();
    assert!(!s.host().claim_live(), "the move happened");
    assert!(s.get("/session").await.session().moved_to.is_some());
    *s.host().current_app.lock().unwrap() = None;
    assert!(s.get("/session").await.session().moved_to.is_none());
}
