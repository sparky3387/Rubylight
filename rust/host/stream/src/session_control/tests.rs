//! Unit tests for session control state transitions, launch locks, and actions.

mod teardown_and_journal;

use super::*;
use crate::{
    display_session::tests::retained_display,
    state::{Session, test_support::Fixture},
};
use butterpollo_config::config::Config;
use butterpollo_session::state::Client;
use std::{sync::Arc, time::Instant};

/// A host with one paired device, which owns whatever the test starts.
struct Setup {
    fixture: Fixture,
    client: Client,
}
impl Setup {
    fn new(settings: &str) -> Self {
        let fixture = Fixture::new();
        let client = fixture.client(u32::MAX);
        *fixture.host.config.write().unwrap() = Config::parse(settings).unwrap();
        Self { fixture, client }
    }
    fn host(&self) -> &crate::state::Shared {
        &self.fixture.host
    }
    fn uuid(&self) -> &str {
        &self.client.uuid
    }
    fn game(&self) -> App {
        self.host().apps.read().unwrap()[0].clone()
    }
    /// The device's game runs.
    fn run_game(&self) {
        let mut running =
            crate::process::RunningApp::with_environment(&self.game(), Default::default()).unwrap();
        running.owner = self.uuid().to_owned();
        *self.host().current_app.lock().unwrap() = Some(running);
    }
    /// The device's game display is kept between its streams.
    fn retain_display(&self) {
        let config = self.host().config.read().unwrap().clone();
        let display = retained_display(&self.fixture.host, &config);
        self.host()
            .app_display
            .lock()
            .unwrap()
            .insert(self.uuid().to_owned(), (display, None));
    }
    fn stream(&self) -> Arc<Session> {
        self.fixture.session(self.client.clone(), Role::Stream)
    }
    /// A game, its display and a stream: `streaming`.
    fn streaming(&self) -> Arc<Session> {
        self.run_game();
        self.retain_display();
        let session = self.stream();
        assert_eq!(self.state(), State::Streaming);
        session
    }
    /// The stream ended by itself and the display is kept: `suspended`.
    fn suspended(&self) -> Arc<Session> {
        let session = self.streaming();
        session.stop();
        assert_eq!(self.state(), State::Suspended);
        session
    }
    fn state(&self) -> State {
        self.host().session_snapshot().state
    }
    /// The journal file, once the writer thread has caught up.
    fn journal(&self) -> Option<Journal> {
        self.host().session_flush();
        Journal::parse(&std::fs::read(self.host().directory.join(JOURNAL)).ok()?)
    }
    fn displays(&self) -> usize {
        self.host().app_display.lock().unwrap().len()
    }
    fn game_running(&self) -> bool {
        self.host().current_app.lock().unwrap().is_some()
    }
}

#[test]
fn a_host_with_no_stream_or_game_is_idle_and_every_action_says_so() {
    let setup = Setup::new("");
    let snapshot = setup.host().session_snapshot();
    assert_eq!(snapshot.state, State::Idle);
    assert!(!snapshot.game_running);
    assert_eq!((snapshot.owner, snapshot.app), (None, None));
    assert_eq!(setup.journal(), None);
    let host = setup.host();
    assert_eq!(host.disconnect_session(None), Err(Refusal::NoSession));
    assert_eq!(host.end_session(None), Err(Refusal::NoSession));
    assert_eq!(host.close_game(setup.uuid()), Err(Refusal::NoSession));
    assert_eq!(setup.state(), State::Idle);
    assert_eq!(setup.journal(), None);
}

#[test]
fn a_stream_makes_the_session_streaming_names_its_owner_and_is_journaled() {
    let setup = Setup::new("");
    let _session = setup.streaming();
    let snapshot = setup.host().session_snapshot();
    assert_eq!(snapshot.owner.as_deref(), Some(setup.uuid()));
    assert!(snapshot.game_running);
    assert_eq!(snapshot.app.unwrap().title, setup.game().name);
    assert!(snapshot.since_unix_ms.is_some());
    assert_eq!(snapshot.suspended_until_unix_ms, None);
    let journal = setup.journal().unwrap();
    assert_eq!(journal.state, State::Streaming);
    assert_eq!(journal.owner.as_deref(), Some(setup.uuid()));
}

#[test]
fn disconnect_suspends_the_session_and_keeps_the_game_and_the_display() {
    let setup = Setup::new("");
    let session = setup.streaming();
    assert_eq!(setup.host().disconnect_session(None), Ok(Outcome::Done));
    assert!(session.stopping());
    let snapshot = setup.host().session_snapshot();
    assert_eq!(snapshot.state, State::Suspended);
    assert_eq!(snapshot.owner.as_deref(), Some(setup.uuid()));
    assert!(snapshot.game_running);
    assert!(setup.game_running());
    assert_eq!(setup.displays(), 1);
    // The deadline is the existing disconnect delay (3 s by default).
    assert_eq!(
        snapshot.suspended_until_unix_ms,
        snapshot.since_unix_ms.map(|since| since + 3000)
    );
    assert_eq!(setup.journal().unwrap().state, State::Suspended);
    // A repeat has no stream to drop.
    assert_eq!(
        setup.host().disconnect_session(None),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(setup.state(), State::Suspended);
}

#[test]
fn a_stream_that_ends_by_itself_suspends_a_game_that_keeps_its_display() {
    let setup = Setup::new("");
    let session = setup.streaming();
    session.stop();
    assert_eq!(setup.state(), State::Suspended);
    // Without a kept display there is nothing to wait for.
    let setup = Setup::new("");
    setup.run_game();
    let session = setup.stream();
    assert_eq!(setup.state(), State::Streaming);
    session.stop();
    let snapshot = setup.host().session_snapshot();
    assert_eq!(snapshot.state, State::Idle);
    assert!(snapshot.game_running);
    assert_eq!(snapshot.owner, None);
    assert_eq!(setup.journal(), None);
}

#[test]
fn end_session_releases_the_stream_and_display_and_leaves_the_game_running() {
    for suspended in [false, true] {
        let setup = Setup::new("");
        let session = if suspended {
            setup.suspended()
        } else {
            setup.streaming()
        };
        assert_eq!(setup.host().end_session(None), Ok(Outcome::Done));
        assert!(session.stopping());
        let snapshot = setup.host().session_snapshot();
        assert_eq!(snapshot.state, State::Idle, "suspended={suspended}");
        assert!(snapshot.game_running);
        assert_eq!(snapshot.owner, None);
        assert_eq!(setup.displays(), 0);
        assert!(setup.game_running());
        assert_eq!(setup.journal(), None);
        // A repeat finds no session.
        assert_eq!(setup.host().end_session(None), Err(Refusal::NoSession));
        assert_eq!(setup.state(), State::Idle);
    }
}

#[test]
fn end_session_waits_for_the_stream_worker_to_release_its_resources() {
    let setup = Setup::new("");
    let session = setup.streaming();
    let id = session.launch.id.clone();
    let host = setup.fixture.host.clone();
    let worker = std::thread::spawn(move || {
        while !host
            .sessions
            .lock()
            .unwrap()
            .active
            .get(&id)
            .is_some_and(|session| session.stopping())
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(60));
        host.sessions.lock().unwrap().active.remove(&id);
    });
    // The deadline only reports the session idle; it removes nothing. So an
    // empty map well before it means End session waited for the worker.
    let wait = Duration::from_secs(30);
    TEARDOWN_WAIT_OVERRIDE.set(Some(wait));
    let started = Instant::now();
    assert_eq!(setup.host().end_session(None), Ok(Outcome::Done));
    TEARDOWN_WAIT_OVERRIDE.set(None);
    assert!(setup.host().sessions.lock().unwrap().active.is_empty());
    assert!(started.elapsed() < wait, "it did not wait for nothing");
    worker.join().unwrap();
}

#[test]
fn close_game_ends_the_game_too_in_every_state_that_has_a_session_or_a_game() {
    // Streaming and suspended: the session and the game end.
    for suspended in [false, true] {
        let setup = Setup::new("");
        if suspended {
            setup.suspended();
        } else {
            setup.streaming();
        }
        assert_eq!(setup.host().close_game(setup.uuid()), Ok(Outcome::Done));
        let snapshot = setup.host().session_snapshot();
        assert_eq!(snapshot.state, State::Idle, "suspended={suspended}");
        assert!(!snapshot.game_running);
        assert!(!setup.game_running());
        assert_eq!(setup.displays(), 0);
        assert_eq!(setup.journal(), None);
        assert_eq!(
            setup.host().close_game(setup.uuid()),
            Err(Refusal::NoSession)
        );
    }
    // A game End session left running: idle with the game, and Close game
    // still closes it.
    let setup = Setup::new("");
    setup.suspended();
    assert_eq!(setup.host().end_session(None), Ok(Outcome::Done));
    let snapshot = setup.host().session_snapshot();
    assert_eq!(snapshot.state, State::Idle);
    assert!(snapshot.game_running);
    assert_eq!(setup.host().close_game("someone"), Ok(Outcome::Done));
    assert!(!setup.game_running());
    assert!(!setup.host().session_snapshot().game_running);
    assert_eq!(setup.state(), State::Idle);
    assert_eq!(setup.journal(), None);
}

#[test]
fn end_session_and_close_game_are_busy_while_a_launch_prepares_or_starts() {
    let setup = Setup::new("");
    setup.run_game();
    let host = setup.host();
    let launch = host.session_begin(setup.uuid(), Some(&setup.game()));
    for starting in [false, true] {
        if starting {
            launch.app_starting();
        }
        let expected = if starting {
            State::Launching
        } else {
            State::Preparing
        };
        assert_eq!(setup.state(), expected);
        assert_eq!(host.end_session(None), Err(Refusal::Busy));
        assert_eq!(host.close_game(setup.uuid()), Err(Refusal::Busy));
        // A disconnect has no stream to drop yet, which is not an error.
        assert_eq!(host.disconnect_session(None), Ok(Outcome::Unchanged));
        // Nothing changed, and the game still runs.
        assert_eq!(setup.state(), expected);
        assert!(setup.game_running());
    }
    let snapshot = host.session_snapshot();
    assert_eq!(snapshot.owner.as_deref(), Some(setup.uuid()));
    assert_eq!(snapshot.app.unwrap().title, setup.game().name);
    // A launch call that fails returns the session to what it was.
    drop(launch);
    assert_eq!(setup.state(), State::Idle);
    assert!(host.session_snapshot().game_running);
}

#[test]
fn end_session_and_close_game_are_busy_while_the_launch_lock_is_held() {
    let setup = Setup::new("");
    setup.suspended();
    let transition = setup.host().launch_transition.lock().unwrap();
    assert_eq!(setup.host().end_session(None), Err(Refusal::Busy));
    assert_eq!(setup.host().close_game(setup.uuid()), Err(Refusal::Busy));
    assert_eq!(setup.state(), State::Suspended);
    assert!(setup.game_running());
    drop(transition);
    assert_eq!(setup.host().end_session(None), Ok(Outcome::Done));
}

#[test]
fn a_host_stop_stops_any_launch_in_progress_without_waiting() {
    let setup = Setup::new("");
    let host = setup.host();
    // No launch: nothing to stop.
    host.stop_launch_for_shutdown();
    let transition = host.launch_transition.lock().unwrap();
    let started = host.launch_started("device");
    assert!(!host.launch_stopped());
    // Under the lock the launch holds: the stop does not wait for it.
    host.stop_launch_for_shutdown();
    assert!(host.launch_stopped());
    drop(started);
    drop(transition);
    assert!(!host.launch_stopped());
    // A launch that waited behind it, or came while the host was stopping, is stopped as it starts.
    host.stop.store(true, std::sync::atomic::Ordering::Release);
    let transition = host.launch_transition.lock().unwrap();
    let started = host.launch_started("another device");
    assert!(host.launch_stopped());
    drop(started);
    drop(transition);
}

#[test]
fn a_quit_stops_only_its_own_device_s_launch_and_waits_just_for_it_to_let_go() {
    let setup = Setup::new("");
    let host = setup.host();
    // Nothing holds the launch lock: nothing to stop, at once.
    assert!(!host.stop_launch(|_| true));
    let (named, named_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let launch = scope.spawn(move || {
            let _transition = host.launch_transition.lock().unwrap();
            let _started = host.launch_started("device");
            named.send(()).unwrap();
            // The launch's preparation command runs until it is stopped.
            let begun = Instant::now();
            while !host.launch_stopped() && begun.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(5));
            }
            host.launch_stopped()
        });
        named_rx.recv().unwrap();
        // Another device's quit leaves it alone, and waits for the lock as it always did.
        assert!(!host.stop_launch(|device| device == "other"));
        assert!(host.launch_transition.try_lock().is_err());
        let begun = Instant::now();
        assert!(host.stop_launch(|device| device == "device"));
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert!(host.launch_transition.try_lock().is_ok());
        assert!(launch.join().unwrap());
    });
    assert!(host.launch_cancellation().is_none());
}

#[test]
fn a_disconnect_or_resume_cannot_cancel_the_launch_of_the_same_device() {
    let setup = Setup::new("");
    let session = setup.streaming();
    // The device's /resume holds the launch lock and has queued its launch:
    // a Disconnect or Resume now would remove that launch.
    let transition = setup.host().launch_transition.lock().unwrap();
    let pending = setup.fixture.launch(setup.client.clone(), Role::Stream);
    let id = pending.id.clone();
    setup
        .host()
        .sessions
        .lock()
        .unwrap()
        .pending
        .insert(id.clone(), pending);
    assert_eq!(setup.host().disconnect_session(None), Err(Refusal::Busy));
    assert!(
        setup
            .host()
            .sessions
            .lock()
            .unwrap()
            .pending
            .contains_key(&id)
    );
    assert!(!session.stopping());
    drop(transition);
    // Once the launch is done the actions run again.
    assert_eq!(setup.host().disconnect_session(None), Ok(Outcome::Done));
    assert!(session.stopping());
}

#[test]
fn a_launch_that_begins_during_a_teardown_keeps_its_state_when_the_teardown_ends() {
    let setup = Setup::new("");
    let _session = setup.suspended();
    let host = setup.host();
    let teardown = host.session_teardown(Scope::Session);
    assert_eq!(setup.state(), State::Stopping);
    // /launch is accepted while the teardown runs.
    let mut launch = host.session_begin(setup.uuid(), Some(&setup.game()));
    assert_eq!(setup.state(), State::Preparing);
    // The teardown ends first: the launch keeps the state.
    drop(teardown);
    assert_eq!(setup.state(), State::Preparing);
    launch.app_starting();
    assert_eq!(setup.state(), State::Launching);
    let pending = setup.fixture.launch(setup.client.clone(), Role::Stream);
    let id = pending.id.clone();
    host.sessions
        .lock()
        .unwrap()
        .pending
        .insert(id.clone(), pending);
    launch.succeed();
    drop(launch);
    assert_eq!(setup.state(), State::Launching);
    host.sessions.lock().unwrap().pending.remove(&id);
    let _stream = setup.stream();
    assert_eq!(setup.state(), State::Streaming);
}

#[test]
fn end_session_ends_only_the_owners_stream_and_display() {
    let setup = Setup::new("");
    let owner_stream = setup.streaming();
    // A second device streams the same game and keeps a display of its own.
    let mut other = setup.client.clone();
    other.uuid = "other-device".into();
    let other_stream = setup.fixture.session(other.clone(), Role::Stream);
    let config = setup.host().config.read().unwrap().clone();
    let display = retained_display(&setup.fixture.host, &config);
    setup
        .host()
        .app_display
        .lock()
        .unwrap()
        .insert(other.uuid.clone(), (display, None));
    assert_eq!(setup.displays(), 2);
    assert_eq!(setup.host().end_session(None), Ok(Outcome::Done));
    assert!(owner_stream.stopping());
    assert!(!other_stream.stopping());
    let displays = setup.host().app_display.lock().unwrap();
    assert_eq!(displays.keys().collect::<Vec<_>>(), [&other.uuid]);
    drop(displays);
    assert!(setup.game_running());
}

#[test]
fn a_launch_moves_through_preparing_and_launching_to_streaming() {
    let setup = Setup::new("");
    setup.run_game();
    setup.retain_display();
    let host = setup.host();
    let mut launch = host.session_begin(setup.uuid(), Some(&setup.game()));
    assert_eq!(setup.state(), State::Preparing);
    launch.app_starting();
    assert_eq!(setup.state(), State::Launching);
    // The launch reply went out and the client has 30 s to connect.
    let pending = setup.fixture.launch(setup.client.clone(), Role::Stream);
    let id = pending.id.clone();
    host.sessions
        .lock()
        .unwrap()
        .pending
        .insert(id.clone(), pending);
    launch.succeed();
    drop(launch);
    assert_eq!(setup.state(), State::Launching);
    host.session_tick();
    assert_eq!(setup.state(), State::Launching);
    // The client connects: the pending launch becomes a stream.
    host.sessions.lock().unwrap().pending.remove(&id);
    let _session = setup.stream();
    let snapshot = host.session_snapshot();
    assert_eq!(snapshot.state, State::Streaming);
    assert_eq!(snapshot.owner.as_deref(), Some(setup.uuid()));
}

#[test]
fn a_launch_nobody_joins_returns_the_session_to_where_it_was() {
    for display in [false, true] {
        let setup = Setup::new("");
        setup.run_game();
        if display {
            setup.retain_display();
        }
        let host = setup.host();
        let mut launch = host.session_begin(setup.uuid(), Some(&setup.game()));
        launch.app_starting();
        let mut pending = setup.fixture.launch(setup.client.clone(), Role::Stream);
        pending.created = Instant::now()
            .checked_sub(Duration::from_secs(31))
            .expect("the clock has run for 31 s");
        host.sessions
            .lock()
            .unwrap()
            .pending
            .insert(pending.id.clone(), pending);
        launch.succeed();
        drop(launch);
        // The 30 s ran out.
        let expected = if display {
            State::Suspended
        } else {
            State::Idle
        };
        assert_eq!(setup.state(), expected, "display={display}");
        assert!(host.session_snapshot().game_running);
    }
}

#[test]
fn a_failed_launch_of_a_suspended_session_leaves_it_suspended() {
    let setup = Setup::new("");
    setup.suspended();
    let launch = setup
        .host()
        .session_begin(setup.uuid(), Some(&setup.game()));
    assert_eq!(setup.state(), State::Preparing);
    drop(launch);
    assert_eq!(setup.state(), State::Suspended);
    assert_eq!(setup.displays(), 1);
}

#[test]
fn only_the_owner_may_disconnect_end_or_close_even_if_the_launch_just_finished() {
    for owner_is_known in [true, false] {
        let setup = Setup::new("");
        let host = setup.host();
        // A stream that came up since the machine last looked: a check made
        // from an earlier snapshot would see no owner and let anyone act.
        setup.run_game();
        setup.retain_display();
        let session = setup.stream();
        if owner_is_known {
            assert_eq!(setup.state(), State::Streaming);
        }
        assert_eq!(
            host.disconnect_session(Some("other")),
            Err(Refusal::NotOwner)
        );
        assert_eq!(host.end_session(Some("other")), Err(Refusal::NotOwner));
        assert_eq!(host.close_game("other"), Err(Refusal::NotOwner));
        assert!(!session.stopping());
        assert!(setup.game_running());
        assert_eq!(setup.displays(), 1);
        assert_eq!(setup.state(), State::Streaming);
        // The owner may.
        assert_eq!(
            host.disconnect_session(Some(setup.uuid())),
            Ok(Outcome::Done)
        );
        assert!(session.stopping());
        assert_eq!(setup.state(), State::Suspended);
        assert_eq!(host.end_session(Some("other")), Err(Refusal::NotOwner));
        assert_eq!(host.end_session(Some(setup.uuid())), Ok(Outcome::Done));
        assert_eq!(host.close_game(setup.uuid()), Ok(Outcome::Done));
    }
}

#[test]
fn close_game_leaves_concurrent_nucleus_streams_running() {
    use butterpollo_session::session::Seat;

    let setup = Setup::new("");
    let host_stream = setup.streaming();
    let mut coop_client = setup.fixture.client(u32::MAX);
    coop_client.uuid = "coop-player".into();
    let mut coop_launch = setup.fixture.launch(coop_client, Role::Stream);
    coop_launch.nucleus = Some(Seat {
        session: 9,
        slot: 0,
    });
    let coop_stream = Session::new(coop_launch, Default::default());
    setup
        .host()
        .sessions
        .lock()
        .unwrap()
        .active
        .insert(coop_stream.launch.id.clone(), coop_stream.clone());

    assert_eq!(setup.host().close_game(setup.uuid()), Ok(Outcome::Done));
    assert!(host_stream.stopping());
    assert!(!coop_stream.stopping());
}

mod wedged_reap_tests {
    use super::super::*;
    use crate::state::test_support::Fixture;
    use std::time::Instant;

    fn seed_app(f: &Fixture, owner: &str, generation: &str) {
        let app = f.host.apps.read().unwrap()[0].clone();
        let mut running =
            crate::process::RunningApp::with_environment(&app, Default::default()).unwrap();
        running.owner = owner.into();
        running.generation = generation.into();
        *f.host.current_app.lock().unwrap() = Some(running);
        *f.host.app_audio.lock().unwrap() = Some(std::sync::Arc::new(
            butterpollo_win_io::audio_route::Route::detached(&f.host.directory),
        ));
    }

    #[test]
    fn session_tick_does_not_block_on_launch_transition_and_leaves_resumed_app_alone() {
        let f = Fixture::new();
        let client = f.client(u32::MAX);
        seed_app(&f, &client.uuid, "gen-1");
        let stale_teardown = Instant::now() - TEARDOWN_MAX_AGE - Duration::from_secs(1);
        f.host
            .sessions
            .lock()
            .unwrap()
            .teardown
            .insert("wedged-1".into(), stale_teardown);

        // Concurrent `/launch` or `/resume` holds `launch_transition` before inserting `pending`.
        let transition = f.host.launch_transition.lock().unwrap();
        let started = Instant::now();
        f.host.session_tick();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "session_tick must not block waiting on launch_transition or stop_app_if"
        );
        assert!(f.host.sessions.lock().unwrap().teardown.is_empty());

        // The launch resumes the same running app and registers its live pending launch.
        let pending = f.launch(client, Role::Stream);
        let id = pending.id.clone();
        f.host
            .sessions
            .lock()
            .unwrap()
            .pending
            .insert(id.clone(), pending);
        drop(transition);

        // Give the reaper worker time to run once `launch_transition` is released;
        // verify it leaves the resumed app and its audio route intact.
        std::thread::sleep(Duration::from_millis(100));
        assert!(f.host.current_app.lock().unwrap().is_some());
        assert!(f.host.app_audio.lock().unwrap().is_some());
        f.host.sessions.lock().unwrap().pending.remove(&id);
    }

    #[test]
    fn wedged_reaper_stops_orphaned_app_once_launch_transition_is_free() {
        let f = Fixture::new();
        let client = f.client(u32::MAX);
        seed_app(&f, &client.uuid, "gen-1");
        let stale_teardown = Instant::now() - TEARDOWN_MAX_AGE - Duration::from_secs(1);
        f.host
            .sessions
            .lock()
            .unwrap()
            .teardown
            .insert("wedged-2".into(), stale_teardown);

        f.host.session_tick();
        let deadline = Instant::now() + Duration::from_secs(5);
        while (f.host.current_app.lock().unwrap().is_some()
            || f.host.app_audio.lock().unwrap().is_some())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.host.current_app.lock().unwrap().is_none());
        assert!(f.host.app_audio.lock().unwrap().is_none());
    }
}
