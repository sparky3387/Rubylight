//! Exercise the negotiated Work feed clock with a real worker process.
//! The caller controls only the local scheduler clock. Worker deadlines,
//! capture times, IPC timeouts and access checks stay on real monotonic time.

use super::super::TestHost;
use super::{DeviceSession, Duration, Instant, connected, host, input};
use butterpollo_media_policy::workstation::{CaptureAction, DecisionReason, Sample, UserChoices};
use host::presentation::{
    Receiver,
    bridge::AccessUnit,
    feed::{Feed, Tick, TickState, WindowSource},
};

fn pressure() -> Sample {
    Sample {
        network_pressure_pct: Some(95),
        ..Default::default()
    }
}

// Read the bitrate and keyframe request observed at the worker end. Polling
// before the deadline must neither finish the submission nor postpone it.
fn picture(
    feed: &mut Feed<impl WindowSource<Encoded = AccessUnit>>,
    host: &mut TestHost,
    receiver: &mut Receiver,
    now: Instant,
    sample: Sample,
    key: bool,
) -> Tick {
    let submission = feed.tick(host, now, sample).unwrap();
    assert_eq!(submission.state, TickState::Encoding);
    assert_eq!(submission.service_time, None);
    assert_eq!(submission.next_due, now + Duration::from_millis(1));
    for us in [0, 100, 999] {
        let early = feed
            .tick(host, now + Duration::from_micros(us), Sample::default())
            .unwrap();
        assert_eq!(early.state, TickState::Waiting);
        assert_eq!(early.next_due, submission.next_due);
    }
    let picture = feed
        .tick(host, submission.next_due, Sample::default())
        .unwrap();
    assert_eq!(picture.state, TickState::Picture);
    assert!(picture.service_time.is_some());
    assert_eq!(picture.decision, submission.decision);
    assert!(picture.decision.preserve_full_chroma);
    assert!(picture.decision.preserve_native_resolution);
    assert!(
        feed.deliver(host, receiver, |_, _, unit| {
            let bytes = unit.bytes.last_chunk::<5>().unwrap();
            assert_eq!(
                u32::from_le_bytes(bytes[..4].try_into().unwrap()),
                picture.decision.target_bitrate_kbps
            );
            assert_eq!(bytes[4], u8::from(key));
            true
        })
        .unwrap()
    );
    picture
}

#[test]
fn contention_and_overrides_are_per_window_and_never_raise_the_worker_cap() {
    let (calls, mut host, _, live) = connected();
    let (mut busy, mut receiver) = input::open(&calls, &mut host, &live.attachment, 125);
    let (mut quiet, mut second) = input::open(&calls, &mut host, &live.attachment, 126);
    let t = busy.next_tick().unwrap();
    let first = picture(&mut busy, &mut host, &mut receiver, t, pressure(), true);
    assert_eq!(first.decision.target_bitrate_kbps, 6000);
    let later = t + Duration::from_millis(1500);
    let throttled = picture(
        &mut busy,
        &mut host,
        &mut receiver,
        later,
        pressure(),
        false,
    );
    assert_eq!(throttled.decision.target_fps, 45);
    assert_eq!(throttled.decision.target_bitrate_kbps, 4800);
    assert_eq!(throttled.next_due - later, Duration::from_nanos(22_222_223));

    let independent = quiet.next_tick().unwrap();
    let other = picture(
        &mut quiet,
        &mut host,
        &mut second,
        independent,
        Sample::default(),
        true,
    );
    assert_eq!(other.decision.target_bitrate_kbps, 6000);
    assert_eq!(other.decision.target_fps, 60);
    assert_eq!(
        other.next_due - independent,
        Duration::from_nanos(16_683_351)
    );

    let locks = UserChoices {
        max_fps: Some(30),
        max_bitrate_kbps: Some(5000),
        lock_bitrate: true,
        lock_fps: true,
        ..UserChoices::default()
    };
    busy.set_choices(locks).unwrap();
    let due = busy.next_tick().unwrap();
    assert_eq!(due - later, Duration::from_nanos(33_333_334));
    let early = busy
        .tick(&mut host, due - Duration::from_nanos(1), pressure())
        .unwrap();
    assert_eq!(early.state, TickState::Waiting);
    assert_eq!(early.next_due, due);
    let locked = picture(&mut busy, &mut host, &mut receiver, due, pressure(), false);
    assert_eq!(locked.decision.target_bitrate_kbps, 5000);
    busy.set_choices(UserChoices {
        max_fps: Some(1000),
        max_bitrate_kbps: Some(u32::MAX),
        ..locks
    })
    .unwrap();
    let due = busy.next_tick().unwrap();
    let capped = picture(&mut busy, &mut host, &mut receiver, due, pressure(), false);
    assert_eq!(capped.decision.target_fps, 60);
    assert_eq!(capped.decision.target_bitrate_kbps, 6000);
}

#[test]
fn authenticated_input_wakes_idle_capture_within_the_fractional_rate_limit() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut feed, mut receiver) = input::open(&calls, &mut host, &owner, 126);
    let t = feed.next_tick().unwrap();
    let first = picture(
        &mut feed,
        &mut host,
        &mut receiver,
        t,
        Sample::default(),
        true,
    );
    let (mut client, _, link, mut sender) =
        input::start(&mut feed, &mut host, &mut receiver, &owner, 1);
    let missing = feed
        .tick(&mut host, first.next_due, Sample::default())
        .unwrap();
    assert_eq!(missing.state, TickState::Idle);
    let quiet = first.next_due + Duration::from_millis(500);
    let idle = feed.tick(&mut host, quiet, Sample::default()).unwrap();
    assert_eq!(idle.state, TickState::Idle);
    assert_eq!(idle.decision.action, CaptureAction::SkipDuplicate);
    assert_eq!(idle.next_due - quiet, Duration::from_millis(250));
    let key = client.queue_key(4, true).unwrap();
    let record = sender.dispatch(&mut client, key).unwrap();
    feed.dispatch_input(&mut host, &receiver, link, &record)
        .unwrap();
    let due = feed.next_tick().unwrap();
    assert_eq!(due - quiet, Duration::from_nanos(16_683_351));
    let early = feed
        .tick(&mut host, due - Duration::from_nanos(1), Sample::default())
        .unwrap();
    assert_eq!(early.state, TickState::Waiting);
    assert_eq!(early.next_due, due);
    let awake = picture(
        &mut feed,
        &mut host,
        &mut receiver,
        due,
        Sample::default(),
        false,
    );
    assert_eq!(awake.decision.reason, DecisionReason::WakeOnInput);
    let release = sender.release(&mut client).unwrap();
    feed.dispatch_input(&mut host, &receiver, link, &release)
        .unwrap();
    // A local time regression must retire the feed, even on a waiting tick.
    assert!(feed.tick(&mut host, due, Sample::default()).is_err());
    assert!(feed.next_tick().is_err());
}

#[test]
fn paired_profile_sets_the_load_threshold_and_revocation_fences_even_an_early_tick() {
    check_revocation(false);
}

#[test]
fn revoke_during_worker_recheck_prevents_synchronous_frame_delivery() {
    check_revocation(true);
}

fn check_revocation(during_delivery: bool) {
    use butterpollo_crypto::crypto::Identity;
    use butterpollo_session::{native::VIEW, state::Client};
    use host::{
        AccessPath::Lan,
        LockPolicy, PresentationId,
        access::{AccessStore, Grant, Profile, Update},
    };
    let root = tempfile::tempdir().unwrap();
    let access = std::sync::Arc::new(AccessStore::new(root.path()));
    let paired = Client {
        uuid: "client".into(),
        name: "Client".into(),
        enabled: true,
        perm: VIEW,
        cert: Identity::generate().unwrap().certificate,
        extra: Default::default(),
    };
    let clients = std::slice::from_ref(&paired);
    let initial = access.snapshot(clients).unwrap();
    let granted = access
        .update(
            clients,
            Update::Grant {
                expected_revision: initial.revision,
                id: initial.devices[0].id.clone(),
                grant: Grant {
                    control: true,
                    ..Grant::view_only()
                },
            },
        )
        .unwrap();
    let configured = access
        .update(
            clients,
            Update::Profile {
                expected_revision: granted.revision,
                profile: Profile::ProtectLocalGaming,
            },
        )
        .unwrap();
    let authorized = || access.control_evidence(clients, &paired, Lan);
    let (calls, mut host) = super::super::platform();
    let device = DeviceSession::new(&paired.uuid, true, true);
    let start = host
        .begin_paired_start(
            device.clone(),
            authorized().unwrap(),
            PresentationId::new(),
            LockPolicy::DisconnectOnLock,
        )
        .unwrap();
    let owner = host
        .complete_paired_start(start, None, || Some((device.clone(), authorized()?)))
        .unwrap()
        .attachment;
    if during_delivery {
        let (mut feed, mut receiver) = input::open(&calls, &mut host, &owner, 124);
        let t = feed.next_tick().unwrap();
        let complete = feed.tick(&mut host, t, Sample::default()).unwrap();
        assert_eq!(complete.state, TickState::Picture);
        assert!(complete.service_time.is_some());
        // The coordinator already checked the live grant. Withdraw it while
        // the final request to the source is outstanding, then regrant it.
        let writer = access.clone();
        let device = paired.clone();
        *calls.media.on_checked.lock().unwrap() = Some(Box::new(move || {
            let roster = std::slice::from_ref(&device);
            let cleared = writer
                .update(
                    roster,
                    Update::RevokeAll {
                        expected_revision: configured.revision,
                    },
                )
                .unwrap();
            writer
                .update(
                    roster,
                    Update::Grant {
                        expected_revision: cleared.revision,
                        id: cleared.devices[0].id.clone(),
                        grant: Grant {
                            control: true,
                            ..Grant::view_only()
                        },
                    },
                )
                .unwrap();
        }));
        assert!(
            feed.deliver(&mut host, &mut receiver, |_, _, _| panic!(
                "revoked picture escaped"
            ))
            .is_err()
        );
        assert!(calls.media.on_checked.lock().unwrap().is_none());
        assert!(authorized().is_some());
        assert!(feed.next_tick().is_err());
        return;
    }
    let (mut feed, mut receiver) = input::open(&calls, &mut host, &owner, 125);
    let t = feed.next_tick().unwrap();
    picture(&mut feed, &mut host, &mut receiver, t, pressure(), true);
    let later = t + Duration::from_millis(750);
    let busy = picture(
        &mut feed,
        &mut host,
        &mut receiver,
        later,
        pressure(),
        false,
    );
    assert_eq!(busy.decision.target_fps, 39);
    assert_eq!(busy.decision.target_bitrate_kbps, 4500);
    let early = later + Duration::from_millis(2);
    assert_eq!(
        feed.tick(&mut host, early, Sample::default())
            .unwrap()
            .state,
        TickState::Waiting
    );
    access
        .update(
            clients,
            Update::RevokeAll {
                expected_revision: configured.revision,
            },
        )
        .unwrap();
    assert!(feed.tick(&mut host, early, Sample::default()).is_err());
    assert!(feed.next_tick().is_err());
    assert!(
        feed.deliver(&mut host, &mut receiver, |_, _, _| panic!())
            .is_err()
    );
}
