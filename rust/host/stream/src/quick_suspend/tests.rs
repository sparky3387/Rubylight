//! Quick Suspend on the host: off by default, who may act, and what devices see.
use super::*;
use crate::state::test_support::Fixture;
use butterpollo_session::state::LAUNCH_APPS;

fn turn_on(f: &Fixture) {
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert("quick_suspend".into(), "manual".into());
}

fn host_control(f: &Fixture) -> Client {
    let mut client = f.client(LAUNCH_APPS);
    client.uuid = "controller-device".into();
    client
        .extra
        .insert("host_control".into(), serde_json::Value::Bool(true));
    client
}

#[test]
fn off_by_default_nothing_is_offered_or_paused() {
    let f = Fixture::new();
    assert!(!crate::extensions::quick_suspend(
        &f.host.config.read().unwrap()
    ));
    let state = status(&f.host);
    assert_eq!(
        (state.state, state.reason),
        (State::Unavailable, Reason::DisabledForApp)
    );
    let client = f.client(LAUNCH_APPS);
    let refused = suspend(&f.host, Who::Device(&client));
    assert_eq!(
        (refused.state, refused.reason),
        (State::Refused, Reason::DisabledForApp)
    );
    assert!(refused.message.unwrap().contains("Quick Suspend is off"));
    // Nothing was written: the journal exists only around a suspend.
    assert!(!journal::path(&f.host.directory).exists());
    assert!(!f.host.quick_suspend.suspended());
}

#[test]
fn only_the_owner_host_control_or_the_console_get_past_the_permission_check() {
    let f = Fixture::new();
    turn_on(&f);
    assert!(crate::extensions::quick_suspend(
        &f.host.config.read().unwrap()
    ));
    assert_eq!(status(&f.host).reason, Reason::NoSession);
    // No session owns the game here: a plain device is no owner.
    let device = f.client(LAUNCH_APPS);
    assert_eq!(
        suspend(&f.host, Who::Device(&device)).reason,
        Reason::NotOwner
    );
    // Host control and the console pass, and find no game to pause.
    let controller = host_control(&f);
    assert_eq!(
        suspend(&f.host, Who::Device(&controller)).reason,
        Reason::NoSession
    );
    assert_eq!(suspend(&f.host, Who::Console).reason, Reason::NoSession);
    assert!(!journal::path(&f.host.directory).exists());
    // A resume with nothing paused answers the state.
    let resumed = resume(&f.host, Who::Device(&device));
    assert_eq!(resumed.state, State::Unavailable);
    resume_for(&f.host, "a test");
    tick(&f.host);
    assert!(!f.host.quick_suspend.suspended());
}

#[test]
fn devices_read_the_same_state_on_the_wire_and_from_the_native_api() {
    let refused = Status::refused(
        &Refused {
            reason: Reason::AntiCheatDetected,
            program: Some("Easy Anti-Cheat".into()),
        },
        Some("Arena".into()),
    );
    let wire = refused.wire(7);
    assert_eq!(
        (wire.request_id, wire.state, wire.reason),
        (7, State::Refused, Reason::AntiCheatDetected)
    );
    let native = refused.native();
    assert_eq!(native.state, SuspendState::Refused);
    assert_eq!(native.reason, "anti_cheat_detected");
    assert!(native.message.unwrap().contains("Easy Anti-Cheat"));
    assert_eq!(native.suspended_since_unix_ms, None);
    let mut journal = Journal::new((1, 2), "Hollow Knight", 1_763_772_200_000);
    journal.processes.push(Record {
        pid: 3,
        started: 4,
        name: "hollow_knight.exe".into(),
    });
    let suspended = suspended_status(&Suspended {
        journal,
        count: 1,
        by: "Phone".into(),
        generation: String::new(),
    });
    let native = suspended.native();
    assert_eq!(native.state, SuspendState::Suspended);
    assert_eq!(native.reason, "none");
    assert_eq!(native.message, None);
    assert_eq!(native.suspended_since_unix_ms, Some(1_763_772_200_000));
    assert_eq!(native.suspended_by.as_deref(), Some("Phone"));
    assert_eq!(suspended.wire(0).suspended_count, 1);
}

/// Resumes that fail, or find every process gone.
struct Fake {
    fails: bool,
}

impl Thaw for Fake {
    fn resume(
        &mut self,
        _: u32,
        _: u64,
    ) -> Result<butterpollo_session::quick_suspend::Resumed, String> {
        if self.fails {
            Err("access denied".into())
        } else {
            Ok(butterpollo_session::quick_suspend::Resumed::Gone)
        }
    }
}

#[test]
fn a_process_that_stays_suspended_stays_in_the_journal_and_blocks_a_new_suspend() {
    let f = Fixture::new();
    turn_on(&f);
    let mut paused = Journal::new(suspend_watch::me(), "Arena", 1_763_772_200_000);
    paused.processes.push(Record {
        pid: 0x7fff_fff0,
        started: 5,
        name: "arena.exe".into(),
    });
    *f.host.quick_suspend.lock() = Some(Suspended {
        journal: paused.clone(),
        count: 1,
        by: "Phone".into(),
        generation: String::new(),
    });
    // The resume fails: the answer names the process, and the journal keeps it.
    let failed = resume_with(&f.host, Who::Console, &mut Fake { fails: true });
    assert_eq!(
        (failed.state, failed.reason),
        (State::Refused, Reason::IoOrOsError)
    );
    assert!(failed.message.unwrap().contains("arena.exe"));
    let left = journal::load(&f.host.directory).unwrap().unwrap();
    assert_eq!(left.processes, paused.processes);
    // It still shows as suspended, so Resume tries again; once that works it is gone.
    assert_eq!(status(&f.host).state, State::Suspended);
    assert_eq!(status(&f.host).suspended_count, 1);
    resume_with(&f.host, Who::Console, &mut Fake { fails: false });
    assert!(!f.host.quick_suspend.suspended());
    assert!(!journal::path(&f.host.directory).exists());
    journal::save(&f.host.directory, &left).unwrap();
    // A new suspend tries it again first, and pauses nothing while it fails.
    let refused = leftovers(&f.host, &mut Fake { fails: true }).unwrap_err();
    assert_eq!(refused.reason, Reason::IoOrOsError);
    assert_eq!(refused.program.as_deref(), Some("arena.exe"));
    assert!(journal::path(&f.host.directory).exists());
    // Once it runs again, or is gone, the journal goes.
    leftovers(&f.host, &mut Fake { fails: false }).unwrap();
    assert!(!journal::path(&f.host.directory).exists());
    // A resume that works clears the journal at once.
    *f.host.quick_suspend.lock() = Some(Suspended {
        journal: paused,
        count: 1,
        by: "Phone".into(),
        generation: String::new(),
    });
    let resumed = resume_with(&f.host, Who::Console, &mut Fake { fails: false });
    assert_ne!(resumed.state, State::Refused);
    assert!(!journal::path(&f.host.directory).exists());
}

#[test]
fn every_way_a_session_ends_resumes_the_game_first() {
    // The teardown points every stop passes, the next stream of the game, a
    // clean shutdown, the wedged-teardown reaper and the housekeeping tick.
    let control = include_str!("../session_control.rs");
    assert_eq!(control.matches("quick_suspend::resume_for(self").count(), 3);
    assert!(control.contains("crate::quick_suspend::tick(self);"));
    // The reaper stops a wedged teardown's app through `stop_app`, whose
    // game teardown resumes before the guard it returns is dropped, and
    // `stop_app` itself ends the app only after that teardown is entered.
    assert!(control.contains("AppStop::TeardownWedged"));
    let teardown = &control[control.find("pub fn session_teardown(").unwrap()..];
    let teardown = &teardown[..teardown.find("pub fn session_begin(").unwrap()];
    assert!(
        teardown
            .find("crate::quick_suspend::resume_for(self")
            .unwrap()
            < teardown.find("Teardown {").unwrap()
    );
    let lifecycle = include_str!("../state/lifecycle.rs").replace("\r\n", "\n");
    let stop_app = &lifecycle[lifecycle.find("pub fn stop_app(").unwrap()
        ..lifecycle.find("pub(super) fn release_audio_by(").unwrap()];
    assert!(
        stop_app.find("self.session_teardown(").unwrap() < stop_app.find("self.end_app(").unwrap()
    );
    // A checkout may turn the file's line ends into CRLF.
    let launch = include_str!("../nvhttp/launch_steps.rs").replace("\r\n", "\n");
    // Within `prepare_launch_app`: a stream of the game runs it again before
    // the app starts. The launch call may span lines, so anchor on its head.
    let prepare = &launch[launch.find("pub(super) fn prepare_launch_app(").unwrap()..];
    let prepare = &prepare[..prepare.find("pub(super) fn retain_launch_app(").unwrap()];
    let resume = prepare.find("quick_suspend::resume_for(h,").unwrap();
    let start = prepare.find("crate::process::launch(").unwrap();
    assert!(resume < start);
    // Another app closes it only after it runs again, and a stream of it
    // runs it again before its display is prepared.
    let replace = &launch[launch.find("fn replace_launch_app(").unwrap()..];
    let replace = &replace[..replace.find("\n}\n").unwrap()];
    let resumed = replace.find("another app replaces the game").unwrap();
    assert!(resumed < replace.find("h.end_app(previous").unwrap());
    assert!(replace.contains("\"a stream of the game starts\""));
}

#[test]
fn protected_roots_report_protected_process_not_no_owned_process() {
    use butterpollo_session::steam::Process;
    use std::collections::BTreeMap;

    let protected = Process {
        pid: 4200,
        parent: 1000,
        started: 0,
        name: "protected.exe".into(),
    };
    let refused = plan_for_roots(&BTreeMap::from([(4200, 0)]), &[protected], 900).unwrap_err();
    assert_eq!(refused.reason, Reason::ProtectedProcess);
    assert_eq!(refused.program.as_deref(), Some("protected.exe"));

    // Even if the live protected root had not yet appeared in `all`, report ProtectedProcess.
    let refused = plan_for_roots(&BTreeMap::from([(4200, 0)]), &[], 900).unwrap_err();
    assert_eq!(refused.reason, Reason::ProtectedProcess);

    // If `all` already shows a different process under a recycled PID (`started != 0`),
    // never misreport it as protected or freeze it.
    let recycled = Process {
        pid: 4200,
        parent: 1000,
        started: 12_345,
        name: "unrelated.exe".into(),
    };
    let refused = plan_for_roots(&BTreeMap::from([(4200, 0)]), &[recycled], 900).unwrap_err();
    assert_eq!(refused.reason, Reason::NoOwnedProcess);
}

struct FakeWebRtcService {
    guests: std::sync::atomic::AtomicUsize,
}

impl crate::webrtc_bridge::WebRtcWebService for FakeWebRtcService {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn console_device(
        &self,
        _h: &crate::state::Shared,
        _username: &str,
    ) -> Result<Client, butterpollo_session::webrtc::protocol::ErrorCode> {
        unreachable!("unused in quick_suspend tests")
    }
    fn console_upgrade(
        &self,
        _h: crate::state::Shared,
        _upgrade: axum::extract::WebSocketUpgrade,
        _sign_in: crate::webrtc_bridge::ConsoleSignIn,
    ) -> axum::response::Response {
        unreachable!("unused in quick_suspend tests")
    }
    fn play_upgrade(
        &self,
        _h: crate::state::Shared,
        _upgrade: axum::extract::WebSocketUpgrade,
        _peer: std::net::SocketAddr,
        _local: std::net::SocketAddr,
        _headers: &axum::http::HeaderMap,
    ) -> axum::response::Response {
        unreachable!("unused in quick_suspend tests")
    }
    fn guest_upgrade(
        &self,
        _h: crate::state::Shared,
        _upgrade: axum::extract::WebSocketUpgrade,
        _peer: std::net::SocketAddr,
        _local: std::net::SocketAddr,
    ) -> axum::response::Response {
        unreachable!("unused in quick_suspend tests")
    }
    fn guests_status(&self) -> serde_json::Value {
        let count = self.guests.load(Ordering::Acquire);
        let guests: Vec<_> = (0..count)
            .map(|id| serde_json::json!({ "id": id + 1 }))
            .collect();
        serde_json::json!({ "guests": guests })
    }
    fn guests_prepare_internet(&self) {}
    fn guests_create(
        &self,
        _permission: butterpollo_session::webrtc::guests::Permission,
        _duration: std::time::Duration,
        _address: Option<String>,
        _internet: bool,
    ) -> Result<
        (crate::webrtc_bridge::InviteInfo, String),
        butterpollo_session::webrtc::guests::InviteError,
    > {
        unreachable!("unused in quick_suspend tests")
    }
    fn guests_revoke(&self, _id: &str) -> bool {
        false
    }
    fn guests_kick(&self, _id: u64) -> bool {
        false
    }
    fn status_json(&self, _config: &butterpollo_config::config::Config) -> serde_json::Value {
        serde_json::json!({})
    }
}

#[test]
fn shared_detects_pending_guest_coop_and_browser_guests() {
    use butterpollo_session::session::{LAUNCH_WAIT, Role, Seat};
    use std::sync::{Arc, atomic::AtomicUsize};
    use std::time::{Duration, Instant};

    let f = Fixture::new();
    assert_eq!(shared(&f.host), None);

    // Live pending device guest launch blocks Quick Suspend with GuestsActive.
    let mut guest_launch = f.launch(f.client(LAUNCH_APPS), Role::Stream);
    guest_launch.options.insert(
        butterpollo_session::multiclient::LAUNCH_OPTION.into(),
        "1".into(),
    );
    let guest_id = guest_launch.id.clone();
    f.host
        .sessions
        .lock()
        .unwrap()
        .pending
        .insert(guest_id.clone(), guest_launch);
    assert_eq!(shared(&f.host), Some(Reason::GuestsActive));

    // Expired pending guest launches are ignored.
    f.host
        .sessions
        .lock()
        .unwrap()
        .pending
        .get_mut(&guest_id)
        .unwrap()
        .created = Instant::now() - LAUNCH_WAIT - Duration::from_secs(1);
    assert_eq!(shared(&f.host), None);
    f.host.sessions.lock().unwrap().pending.clear();

    // Live pending Nucleus Co-op launch blocks Quick Suspend with CoopSession.
    let mut coop_launch = f.launch(f.client(LAUNCH_APPS), Role::Stream);
    coop_launch.nucleus = Some(Seat {
        session: 1,
        slot: 0,
    });
    f.host
        .sessions
        .lock()
        .unwrap()
        .pending
        .insert(coop_launch.id.clone(), coop_launch);
    assert_eq!(shared(&f.host), Some(Reason::CoopSession));
    f.host.sessions.lock().unwrap().pending.clear();

    // Active WebRTC browser guests block Quick Suspend with GuestsActive.
    let webrtc = Arc::new(FakeWebRtcService {
        guests: AtomicUsize::new(0),
    });
    let svc: Arc<dyn crate::webrtc_bridge::WebRtcWebService> = webrtc.clone();
    f.host.get_or_init_webrtc_service(|| svc);
    assert_eq!(shared(&f.host), None);
    webrtc.guests.store(1, Ordering::Release);
    assert_eq!(shared(&f.host), Some(Reason::GuestsActive));
    webrtc.guests.store(0, Ordering::Release);
    assert_eq!(shared(&f.host), None);
}

#[test]
fn resume_with_rev_rejects_unauthorized_caller_concurrent_with_suspend() {
    use butterpollo_session::session::Role;

    let f = Fixture::new();
    turn_on(&f);
    let owner = f.client(LAUNCH_APPS);
    let _session = f.session(owner.clone(), Role::Stream);
    let mut non_owner = owner.clone();
    non_owner.uuid = "intruder-device".into();
    non_owner.name = "Intruder".into();

    // Simulate an in-flight suspend holding `quick_suspend` while the slot is
    // still empty: a concurrent non-owner resume must still verify permission
    // under the lock once the suspend completes, instead of observing
    // `suspended() == false`, skipping authorization, and thawing the game.
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let host = f.host.clone();
    let intruder = non_owner.clone();
    let mut slot = f.host.quick_suspend.lock();
    let worker = std::thread::spawn(move || {
        entered_tx.send(()).unwrap();
        resume_with_rev(&host, Who::Device(&intruder), &mut Fake { fails: false })
    });
    entered_rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));

    let mut paused = Journal::new(suspend_watch::me(), "Arena", 1_763_772_200_000);
    paused.processes.push(Record {
        pid: 0x7fff_fff1,
        started: 9,
        name: "arena.exe".into(),
    });
    *slot = Some(Suspended {
        journal: paused,
        count: 1,
        by: owner.name.clone(),
        generation: String::new(),
    });
    let _ = f.host.quick_suspend.changed();
    drop(slot);

    let (status, _) = worker.join().unwrap();
    assert_eq!(
        (status.state, status.reason),
        (State::Refused, Reason::NotOwner)
    );
    assert!(
        f.host.quick_suspend.suspended(),
        "unauthorized concurrent resume must not thaw the newly suspended game"
    );

    // Direct `thaw_with` check under lock also rejects a non-owner and keeps it suspended.
    assert_eq!(
        thaw_with(
            &f.host,
            "resumed",
            Some((Who::Device(&non_owner), Some(owner.uuid.as_str()))),
            &mut Fake { fails: false },
        ),
        Err(ThawError::Denied(Reason::NotOwner))
    );
    assert!(f.host.quick_suspend.suspended());

    // The legitimate owner can still resume it.
    let resumed = resume_with(&f.host, Who::Device(&owner), &mut Fake { fails: false });
    assert_ne!(resumed.state, State::Refused);
    assert!(!f.host.quick_suspend.suspended());
}

#[test]
fn filter_session_processes_keeps_only_matching_session_pids_from_single_snapshot() {
    use butterpollo_session::steam::Process;
    let all = vec![
        Process {
            pid: 100,
            parent: 1,
            started: 10,
            name: "game.exe".into(),
        },
        Process {
            pid: 200,
            parent: 1,
            started: 20,
            name: "other-session.exe".into(),
        },
    ];
    let filtered = filter_session_processes(&all, |pid| pid == 100);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].pid, 100);
}
