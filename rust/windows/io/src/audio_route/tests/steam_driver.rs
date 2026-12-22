//! Unit tests for Steam Streaming Speakers INF installation, warm-up, and default restoration.

use super::*;
use std::sync::{MutexGuard, PoisonError};

// Each install releases STEAM_INSTALL while running callbacks. Keep the
// entire setup, exercise and assertions of each shared-state test together
// without holding that production lock across a callback.
struct InstallFixture {
    _serial: MutexGuard<'static, ()>,
    previous: Option<SteamInstall>,
}

fn install_fixture() -> InstallFixture {
    static SERIAL: Mutex<()> = Mutex::new(());
    let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    InstallFixture {
        _serial: serial,
        previous: STEAM_INSTALL.lock().unwrap().take(),
    }
}

impl Drop for InstallFixture {
    fn drop(&mut self) {
        *STEAM_INSTALL.lock().unwrap_or_else(PoisonError::into_inner) = self.previous.take();
    }
}

#[test]
fn a_futile_install_is_not_repeated_for_the_same_driver_only() {
    let profile = Path::new("C:/profile");
    let driver = SteamInf {
        len: 1,
        modified: None,
    };
    let newer = SteamInf {
        len: 2,
        modified: None,
    };
    assert!(steam_install_due(None, profile, Some(&driver)));
    let futile = SteamInstall::Futile {
        directory: profile.into(),
        inf: Some(driver.clone()),
    };
    assert!(!steam_install_due(Some(&futile), profile, Some(&driver)));
    // Another profile, a newer driver, or a driver that appeared since: installed.
    assert!(steam_install_due(
        Some(&futile),
        Path::new("C:/other"),
        Some(&driver)
    ));
    assert!(steam_install_due(Some(&futile), profile, Some(&newer)));
    assert!(steam_install_due(Some(&futile), profile, None));
    // An install already running is never started beside.
    let running = SteamInstall::Installing {
        directory: profile.into(),
        before: [None, None, None],
        inf: Some(driver.clone()),
    };
    assert!(!steam_install_due(Some(&running), profile, Some(&driver)));
}

#[test]
fn a_futile_install_runs_again_after_its_endpoint_appears() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let _fixture = install_fixture();
    let before = [None, None, None];
    let driver = SteamInf {
        len: 1,
        modified: None,
    };
    let mut installs = 0;
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &before,
        Vec::new(),
        |_| {
            installs += 1;
            true
        },
        || Ok(Vec::new()),
        Duration::ZERO,
        |_, _| true,
    )?;
    assert_eq!((installs, installed), (1, true));
    assert!(matches!(
        STEAM_INSTALL.lock().unwrap().as_ref(),
        Some(SteamInstall::Futile { .. })
    ));
    // No endpoint for the same driver: not installed again.
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &before,
        Vec::new(),
        |_| panic!("a futile install must not run again"),
        || unreachable!("nor wait for an endpoint"),
        Duration::ZERO,
        |_, _| true,
    )?;
    assert!(!installed);
    // Windows lists the endpoint: the futile record is dropped.
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &before,
        vec![steam_endpoint("{steam}")],
        |_| panic!("a listed endpoint needs no install"),
        || unreachable!("nor wait for one"),
        Duration::ZERO,
        |_, _| true,
    )?;
    assert!(!installed);
    assert!(STEAM_INSTALL.lock().unwrap().is_none());
    // Gone again: the driver is installed for again.
    let mut installs = 0;
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &before,
        Vec::new(),
        |_| {
            installs += 1;
            false
        },
        || Ok(Vec::new()),
        Duration::ZERO,
        |_, _| true,
    )?;
    assert_eq!((installs, installed), (1, false));
    Ok(())
}

#[test]
fn a_newer_steam_driver_is_installed_again() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let _fixture = install_fixture();
    let driver = SteamInf {
        len: 1,
        modified: None,
    };
    let newer = SteamInf {
        len: 2,
        modified: Some(std::time::SystemTime::UNIX_EPOCH),
    };
    *STEAM_INSTALL.lock().unwrap() = Some(SteamInstall::Futile {
        directory: directory.path().into(),
        inf: Some(driver.clone()),
    });
    let mut installs = 0;
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&newer),
        &[None, None, None],
        Vec::new(),
        |_| {
            installs += 1;
            false
        },
        || Ok(Vec::new()),
        Duration::ZERO,
        |_, _| true,
    )?;
    assert_eq!((installs, installed), (1, false));
    Ok(())
}

#[test]
fn a_launch_does_not_wait_for_a_running_install() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let _fixture = install_fixture();
    *STEAM_INSTALL.lock().unwrap() = Some(SteamInstall::Installing {
        directory: directory.path().into(),
        before: [Some("speakers".into()), Some("speakers".into()), None],
        inf: None,
    });
    let began = std::time::Instant::now();
    let (_, installed) = steam_speakers_with(
        directory.path(),
        None,
        &[None, None, None],
        Vec::new(),
        |_| panic!("a launch must not install beside a running install"),
        || unreachable!("nor wait for its endpoint"),
        STEAM_ENDPOINT_WAIT,
        |_, _| true,
    )?;
    assert!(!installed);
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "the launch waited"
    );
    // The running install is left alone.
    assert!(matches!(
        STEAM_INSTALL.lock().unwrap().as_ref(),
        Some(SteamInstall::Installing { .. })
    ));
    Ok(())
}

#[test]
fn an_install_that_could_not_put_the_defaults_back_is_retried_by_the_next_route() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let _fixture = install_fixture();
    let users = [
        Some("{physical}".to_owned()),
        Some("{physical}".to_owned()),
        None,
    ];
    let driver = SteamInf {
        len: 1,
        modified: None,
    };
    let mut installs = 0;
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &users,
        Vec::new(),
        |_| {
            installs += 1;
            true
        },
        || Ok(Vec::new()),
        Duration::ZERO,
        // The restore cannot put the moved defaults back now.
        |_, _| false,
    )?;
    assert_eq!((installs, installed), (1, true));
    assert!(matches!(
        STEAM_INSTALL.lock().unwrap().as_ref(),
        Some(SteamInstall::Unrestored { .. })
    ));
    // A route snapshot meanwhile still keeps the user's devices.
    let all = [steam_endpoint("{steam}")];
    let moved = [Some("{steam}".to_owned()), Some("{steam}".to_owned()), None];
    let left = STEAM_INSTALL.lock().unwrap().clone();
    assert_eq!(snapshot_defaults(moved, None, &all, left.as_ref()), users);
    // The next route puts them back from the install's own snapshot, and the
    // same driver is not installed again.
    let mut retried = None;
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &[None, None, None],
        Vec::new(),
        |_| panic!("the driver found no endpoint; it is not installed again"),
        || unreachable!("nor waited for"),
        Duration::ZERO,
        |before, _| {
            retried = Some(before.to_vec());
            true
        },
    )?;
    assert!(!installed);
    assert_eq!(retried.as_deref(), Some(&users[..]));
    assert!(matches!(
        STEAM_INSTALL.lock().unwrap().as_ref(),
        Some(SteamInstall::Futile { .. })
    ));
    Ok(())
}

#[test]
fn the_warm_up_skips_routes_that_never_install_speakers() -> Result<()> {
    // The default route streams system audio without playing it on the PC.
    assert!(wants_virtual_speakers(&Config::parse("")?));
    for off in [
        "play_audio_on_pc = true\n",
        "stream_audio = false\n",
        "audio_capture_mode = game\n",
        "audio_sink_capture_only = true\naudio_sink = HDMI TV\n",
    ] {
        assert!(!wants_virtual_speakers(&Config::parse(off)?), "{off}");
    }
    Ok(())
}

struct FakeDefaults {
    current: std::cell::RefCell<[Option<String>; 3]>,
    switches: std::cell::RefCell<Vec<(String, i32)>>,
    refuses: bool,
}

impl FakeDefaults {
    fn new(current: [Option<String>; 3]) -> Self {
        Self {
            current: std::cell::RefCell::new(current),
            switches: Default::default(),
            refuses: false,
        }
    }
    fn refusing(current: [Option<String>; 3]) -> Self {
        Self {
            refuses: true,
            ..Self::new(current)
        }
    }
}

impl Defaults for FakeDefaults {
    fn defaults(&self) -> Result<[Option<String>; 3]> {
        Ok(self.current.borrow().clone())
    }
    fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        self.switches.borrow_mut().push((id.into(), role.0));
        if self.refuses {
            return Err(anyhow::anyhow!("Windows refused the default switch"));
        }
        let index = if role == eConsole {
            0
        } else if role == eMultimedia {
            1
        } else {
            2
        };
        self.current.borrow_mut()[index] = Some(id.into());
        Ok(())
    }
}

#[test]
fn an_install_that_moves_the_defaults_puts_the_users_back() -> Result<()> {
    let users = [
        Some("speakers".to_owned()),
        Some("speakers".to_owned()),
        Some("headset mic".to_owned()),
    ];
    let steam = |id: &str| id == "steam";
    // Installation moved console and multimedia to the Steam speakers.
    let audio = FakeDefaults::new([
        Some("steam".to_owned()),
        Some("steam".to_owned()),
        Some("headset mic".to_owned()),
    ]);
    assert!(restore_install_defaults(&users, &audio, steam)?);
    assert_eq!(audio.defaults()?, users);
    assert_eq!(audio.switches.borrow().len(), 2);
    // Nothing moved: no switch at all.
    let audio = FakeDefaults::new(users.clone());
    assert!(!restore_install_defaults(&users, &audio, steam)?);
    assert!(audio.switches.borrow().is_empty());
    // A stream or the user moved a role to another device meanwhile: theirs is
    // left alone.
    let audio = FakeDefaults::new([
        Some("TV".to_owned()),
        Some("TV".to_owned()),
        Some("headset mic".to_owned()),
    ]);
    assert!(!restore_install_defaults(&users, &audio, steam)?);
    assert!(audio.switches.borrow().is_empty());
    // Windows refuses: the caller keeps the snapshot and tries again later.
    let audio = FakeDefaults::refusing([
        Some("steam".to_owned()),
        Some("steam".to_owned()),
        Some("headset mic".to_owned()),
    ]);
    assert!(restore_install_defaults(&users, &audio, steam).is_err());
    Ok(())
}

#[test]
fn a_snapshot_taken_during_an_install_keeps_the_users_defaults() {
    let users = [
        Some("{physical}".to_owned()),
        Some("{physical}".to_owned()),
        None,
    ];
    let moved = [Some("{steam}".to_owned()), Some("{steam}".to_owned()), None];
    let running = SteamInstall::Installing {
        directory: "C:/profile".into(),
        before: users.clone(),
        inf: None,
    };
    let all = [steam_endpoint("{steam}")];
    // An install moved the console and multimedia roles to its endpoint before
    // putting the user's back: the stream must journal the user's device.
    assert_eq!(
        snapshot_defaults(moved.clone(), None, &all, Some(&running)),
        users
    );
    // Without the running install's snapshot the moved endpoint is host-owned and
    // the user's speaker would not be put back at all (issue: lost defaults).
    assert_eq!(
        snapshot_defaults(moved, None, &all, None),
        [None, None, None]
    );
}

#[test]
fn refresh_error_after_install_restores_or_preserves_unrestored_defaults() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let _fixture = install_fixture();
    let users = [
        Some("{physical}".to_owned()),
        Some("{physical}".to_owned()),
        None,
    ];
    let driver = SteamInf {
        len: 3,
        modified: None,
    };

    // Case 1: restore fails after refresh() errors -> `before` is preserved in `Unrestored`.
    let mut restored_calls = 0;
    let err = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &users,
        Vec::new(),
        |_| true,
        || bail!("endpoint enumeration failed"),
        Duration::ZERO,
        |before, _| {
            restored_calls += 1;
            assert_eq!(before, &users);
            false
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("endpoint enumeration failed"));
    assert_eq!(restored_calls, 1);
    assert_eq!(
        *STEAM_INSTALL.lock().unwrap(),
        Some(SteamInstall::Unrestored {
            directory: directory.path().into(),
            before: users.clone(),
            inf: Some(driver.clone()),
            appeared: true,
        })
    );

    // Case 2: restore succeeds after refresh() errors -> state is abandoned cleanly.
    *STEAM_INSTALL.lock().unwrap() = None;
    let mut restored_calls = 0;
    let err = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &users,
        Vec::new(),
        |_| true,
        || bail!("endpoint enumeration failed"),
        Duration::ZERO,
        |before, _| {
            restored_calls += 1;
            assert_eq!(before, &users);
            true
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("endpoint enumeration failed"));
    assert_eq!(restored_calls, 1);
    assert!(STEAM_INSTALL.lock().unwrap().is_none());
    Ok(())
}

#[test]
fn concurrent_unrestored_retry_does_not_clobber_active_installing_state() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let _fixture = install_fixture();
    let users = [Some("{physical}".to_owned()), None, None];
    let driver = SteamInf {
        len: 4,
        modified: None,
    };
    *STEAM_INSTALL.lock().unwrap() = Some(SteamInstall::Unrestored {
        directory: directory.path().into(),
        before: users.clone(),
        inf: Some(driver.clone()),
        appeared: false,
    });
    let concurrent = SteamInstall::Installing {
        directory: directory.path().into(),
        before: [Some("{other}".to_owned()), None, None],
        inf: Some(driver.clone()),
    };
    let concurrent_expected = concurrent.clone();
    let (_, installed) = steam_speakers_with(
        directory.path(),
        Some(&driver),
        &users,
        Vec::new(),
        |_| panic!("must not install while another thread is Installing"),
        || unreachable!(),
        Duration::ZERO,
        |_, _| {
            // Simulate another thread transitioning STEAM_INSTALL to Installing
            // while our unrestored retry was restoring defaults.
            *STEAM_INSTALL.lock().unwrap() = Some(concurrent.clone());
            true
        },
    )?;
    assert!(!installed);
    assert_eq!(
        *STEAM_INSTALL.lock().unwrap(),
        Some(concurrent_expected),
        "retried Unrestored must not overwrite a concurrent Installing state"
    );
    Ok(())
}

#[test]
fn restore_if_idle_skips_when_stream_is_active_and_runs_when_idle() {
    let idle: Mutex<Option<Active>> = Mutex::new(None);
    let mut ran = false;
    assert!(restore_if_idle(&idle, || {
        ran = true;
        true
    }));
    assert!(ran);

    let active = Mutex::new(Some(Active {
        directory: PathBuf::from("C:/profile"),
        sink: "{steam}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 1,
        channels: BTreeMap::new(),
    }));
    let mut ran = false;
    assert!(!restore_if_idle(&active, || {
        ran = true;
        true
    }));
    assert!(
        !ran,
        "warm-up must not revert defaults while a stream is active"
    );

    // Also skips when the mutex is currently held by another thread.
    let _held = idle.lock().unwrap();
    let mut ran = false;
    assert!(!restore_if_idle(&idle, || {
        ran = true;
        true
    }));
    assert!(!ran);
}

#[test]
fn steam_speakers_install_decisions_and_unlocked_execution() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let driver = SteamInf {
        len: 1,
        modified: None,
    };
    // With a virtual sink already present and no unrestored install, no install work is needed.
    assert!(!needs_steam_speakers_install_with(
        None,
        dir.path(),
        &Config::default(),
        &[steam_endpoint("{steam}")],
        true,
    ));
    // With no virtual sink and INF present + install enabled, install work is needed.
    assert!(needs_steam_speakers_install_with(
        None,
        dir.path(),
        &Config::default(),
        &[],
        true,
    ));
    // With an unrestored install pending, `needs_steam_speakers_install_with` triggers unlocked work.
    let unrestored = SteamInstall::Unrestored {
        directory: dir.path().into(),
        before: [Some("{speakers}".into()), None, None],
        inf: Some(driver),
        appeared: false,
    };
    assert!(needs_steam_speakers_install_with(
        Some(&unrestored),
        dir.path(),
        &Config::default(),
        &[steam_endpoint("{steam}")],
        false,
    ));

    // `restore_when_inactive_with` skips when another launch already populated `ACTIVE`
    // and runs when `ACTIVE` is still `None`.
    let idle: Mutex<Option<Active>> = Mutex::new(None);
    let mut ran = false;
    assert!(restore_when_inactive_with(&idle, || {
        ran = true;
        true
    }));
    assert!(ran);

    let busy = Mutex::new(Some(Active {
        directory: dir.path().into(),
        sink: "{steam}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 1,
        channels: BTreeMap::new(),
    }));
    let mut ran = false;
    assert!(!restore_when_inactive_with(&busy, || {
        ran = true;
        true
    }));
    assert!(!ran);
    Ok(())
}

#[test]
fn disabled_virtual_sink_skips_inf_install_and_reenables_with_journal_safety() -> Result<()> {
    let steam_disabled = steam_endpoint("{steam-disabled}");
    assert!(has_disabled_virtual_sink(std::slice::from_ref(
        &steam_disabled
    )));
    assert!(!has_disabled_virtual_sink(&[user_sink_endpoint("{cable}")]));

    // Hardware ID multi-SZ encoding for ROOT\SteamStreamingSpeakers has double-NUL UTF-16LE end.
    let bytes = multi_sz_utf16_bytes(r"ROOT\SteamStreamingSpeakers");
    assert!(bytes.len().is_multiple_of(2));
    assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    let decoded = String::from_utf16(
        &bytes[..bytes.len() - 4]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect::<Vec<_>>(),
    )?;
    assert_eq!(decoded, r"ROOT\SteamStreamingSpeakers");

    // Candidate selection: finds disabled Steam Streaming Speakers when no active virtual sink exists.
    let speakers = Endpoint {
        id: "{speakers}".into(),
        name: "Haut-parleurs (High Definition Audio Device)".into(),
        description: "Haut-parleurs".into(),
        adapter: "High Definition Audio Device".into(),
        default: true,
        virtual_sink: false,
    };
    let default_cfg = Config::default();
    assert_eq!(
        disabled_virtual_sink_candidate(
            std::slice::from_ref(&speakers),
            std::slice::from_ref(&steam_disabled),
            &default_cfg
        )
        .map(|ep| ep.id.as_str()),
        Some("{steam-disabled}")
    );
    // Already active: does not re-enable anything.
    assert!(
        disabled_virtual_sink_candidate(
            &[speakers.clone(), steam_endpoint("{steam-active}")],
            std::slice::from_ref(&steam_disabled),
            &default_cfg
        )
        .is_none()
    );
    // Configured custom virtual_sink that is disabled is selected; when active, None.
    let custom_cfg = Config::parse("virtual_sink=VB-Audio Virtual Cable\n")?;
    let disabled_cable = user_sink_endpoint("{cable-disabled}");
    assert_eq!(
        disabled_virtual_sink_candidate(
            std::slice::from_ref(&speakers),
            std::slice::from_ref(&disabled_cable),
            &custom_cfg
        )
        .map(|ep| ep.id.as_str()),
        Some("{cable-disabled}")
    );
    assert!(
        disabled_virtual_sink_candidate(
            &[speakers, disabled_cable.clone()],
            std::slice::from_ref(&disabled_cable),
            &custom_cfg
        )
        .is_none()
    );

    // Re-enable helper arms the recovery journal BEFORE mutating endpoint visibility.
    let events = std::cell::RefCell::new(Vec::new());
    let mut polls = 0usize;
    let active = reenable_disabled_virtual_sink_with(
        &steam_disabled,
        || {
            events.borrow_mut().push("arm_journal".to_owned());
            Ok(())
        },
        |id, visible| {
            events
                .borrow_mut()
                .push(format!("visibility:{id}:{visible}"));
            Ok(())
        },
        || {
            polls += 1;
            Ok(vec![steam_disabled.clone()])
        },
        Duration::from_millis(200),
    )
    .map_err(|e| e.error)?;
    assert_eq!(active.len(), 1);
    assert_eq!(polls, 1);
    assert_eq!(
        *events.borrow(),
        vec![
            "arm_journal".to_owned(),
            "visibility:{steam-disabled}:true".to_owned(),
        ]
    );

    // If the re-enabled endpoint never appears active, visibility is rolled back to false.
    let mut rollback_events = Vec::new();
    let err = reenable_disabled_virtual_sink_with(
        &steam_disabled,
        || Ok(()),
        |id, visible| {
            rollback_events.push(format!("visibility:{id}:{visible}"));
            Ok(())
        },
        || Ok(Vec::new()),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(err.to_string().contains("did not become active"), "{err}");
    assert!(!err.journal_must_remain_armed);
    assert_eq!(
        rollback_events,
        vec![
            "visibility:{steam-disabled}:true".to_owned(),
            "visibility:{steam-disabled}:false".to_owned(),
        ]
    );

    // If arming the journal fails, visibility is never touched.
    let mut touched = false;
    assert!(
        reenable_disabled_virtual_sink_with(
            &steam_disabled,
            || bail!("disk full"),
            |_, _| {
                touched = true;
                Ok(())
            },
            || unreachable!(),
            Duration::ZERO,
        )
        .is_err()
    );
    assert!(!touched);
    Ok(())
}

#[test]
fn post_enable_enumeration_failure_with_failed_rollback_preserves_armed_recovery_journal()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let steam_disabled = steam_endpoint("{steam-disabled}");
    let before = std::array::from_fn(|_| Some("{speakers}".into()));

    // 1. Post-enable enumeration error + FAILED rollback: rollback is attempted,
    //    `journal_must_remain_armed` is true, and `audio-recovery.json` keeps
    //    `reenabled_endpoint = Some("{steam-disabled}")` intact.
    let mut visibility_calls = Vec::new();
    let err = try_reenable_disabled_virtual_sink_with(
        dir.path(),
        &steam_disabled,
        None,
        &before,
        Default::default(),
        false,
        |_| Ok(()),
        |id, visible| {
            visibility_calls.push((id.to_owned(), visible));
            if visible {
                Ok(())
            } else {
                bail!("policy config service unavailable during rollback")
            }
        },
        || bail!("IMMDeviceEnumerator::EnumAudioEndpoints failed"),
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(err.journal_must_remain_armed);
    assert_eq!(
        visibility_calls,
        vec![
            ("{steam-disabled}".to_owned(), true),
            ("{steam-disabled}".to_owned(), false),
        ]
    );
    let persisted = read_journal(dir.path())?;
    assert_eq!(
        persisted.reenabled_endpoint.as_deref(),
        Some("{steam-disabled}"),
        "failed rollback must leave armed recovery journal intact on disk"
    );
    assert_eq!(persisted.before, before);

    // 2. Post-enable enumeration error + SUCCEEDED rollback: clears the newly-armed
    //    `reenabled_endpoint` back to the prior state.
    let dir2 = tempfile::tempdir()?;
    let err2 = try_reenable_disabled_virtual_sink_with(
        dir2.path(),
        &steam_disabled,
        None,
        &before,
        Default::default(),
        false,
        |_| Ok(()),
        |_, _| Ok(()),
        || bail!("IMMDeviceEnumerator::EnumAudioEndpoints failed"),
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(!err2.journal_must_remain_armed);
    let restored = read_journal(dir2.path())?;
    assert_eq!(restored.reenabled_endpoint, None);
    Ok(())
}

#[test]
fn refuses_second_disabled_sink_while_earlier_reenabled_endpoint_remains_armed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let before = std::array::from_fn(|_| Some("{speakers}".into()));
    let armed_journal = Journal {
        before: before.clone(),
        reenabled_endpoint: Some("{steam-disabled-a}".into()),
        ..Journal::default()
    };
    save(dir.path(), &armed_journal)?;

    let sink_b = steam_endpoint("{steam-disabled-b}");
    let mut marked = false;
    let mut visibility_calls = Vec::new();
    let mut refreshed = false;

    let err = try_reenable_disabled_virtual_sink_with(
        dir.path(),
        &sink_b,
        Some(&armed_journal),
        &before,
        Default::default(),
        false,
        |_| {
            marked = true;
            Ok(())
        },
        |id, visible| {
            visibility_calls.push((id.to_owned(), visible));
            Ok(())
        },
        || {
            refreshed = true;
            Ok(Vec::new())
        },
        Duration::from_millis(50),
    )
    .unwrap_err();

    assert!(err.journal_must_remain_armed);
    assert!(
        err.to_string().contains("{steam-disabled-a}"),
        "error should name the unresolved armed endpoint: {err}"
    );
    assert!(!marked, "must not re-mark audio when refusing second sink");
    assert!(
        visibility_calls.is_empty(),
        "must not toggle visibility for second disabled sink"
    );
    assert!(
        !refreshed,
        "must not poll endpoints for refused second sink"
    );

    let persisted = read_journal(dir.path())?;
    assert_eq!(
        persisted.reenabled_endpoint.as_deref(),
        Some("{steam-disabled-a}"),
        "earlier armed recovery obligation for sink A must remain untouched on disk"
    );
    assert_eq!(persisted.before, before);
    Ok(())
}

#[test]
fn headless_baseline_allows_redisabling_sole_reenabled_sink_while_preserving_deferrals()
-> Result<()> {
    struct HeadlessRestoreBackend {
        playback: Mutex<[Option<String>; 3]>,
        active_playback: Mutex<std::result::Result<Vec<Endpoint>, String>>,
        visibility_calls: Mutex<Vec<(String, bool)>>,
    }
    impl RestoreBackend for HeadlessRestoreBackend {
        fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
            Ok(if flow == eRender {
                self.playback.lock().unwrap().clone()
            } else {
                Default::default()
            })
        }
        fn set_default(&self, id: &str, role: ERole) -> Result<()> {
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
        fn active_playback_endpoints(&self) -> Result<Vec<Endpoint>> {
            self.active_playback
                .lock()
                .unwrap()
                .clone()
                .map_err(|msg| anyhow::anyhow!(msg))
        }
    }

    let steam = steam_endpoint("{steam}");
    let usb_mic = Endpoint {
        id: "{usb-mic}".into(),
        name: "USB Mic".into(),
        description: "Microphone".into(),
        adapter: "USB Audio".into(),
        default: false,
        virtual_sink: false,
    };
    let usb_dac = Endpoint {
        id: "{usb-dac}".into(),
        name: "USB DAC".into(),
        description: "Speakers".into(),
        adapter: "USB Audio".into(),
        default: false,
        virtual_sink: false,
    };

    // 1. Pre-enable on a verified headless PC records `had_no_playback_endpoints = true`.
    let dir = tempfile::tempdir()?;
    let active = try_reenable_disabled_virtual_sink_with(
        dir.path(),
        &steam,
        None,
        &[None, None, None],
        Default::default(),
        true,
        |_| Ok(()),
        |_, _| Ok(()),
        || Ok(vec![steam.clone()]),
        Duration::from_millis(50),
    )
    .map_err(|e| e.error)?;
    assert_eq!(active.len(), 1);
    let pre_journal = read_journal(dir.path())?;
    assert!(pre_journal.had_no_playback_endpoints);
    assert_eq!(pre_journal.reenabled_endpoint.as_deref(), Some("{steam}"));

    // 2. Teardown on that verified headless PC: `{steam}` is Windows' default AND the sole
    // active `eRender` playback endpoint (even when an active `eCapture` USB mic is in `all`).
    // Recovery MUST re-disable `{steam}` directly and clear the journal (#322).
    let journal = Journal {
        before: [None, None, None],
        applied: "{steam}".into(),
        reenabled_endpoint: Some("{steam}".into()),
        had_no_playback_endpoints: true,
        ..Journal::default()
    };
    save(dir.path(), &journal)?;
    let all_with_mic = vec![steam.clone(), usb_mic];
    let backend = HeadlessRestoreBackend {
        playback: Mutex::new(std::array::from_fn(|_| Some("{steam}".into()))),
        active_playback: Mutex::new(Ok(vec![steam.clone()])),
        visibility_calls: Mutex::new(Vec::new()),
    };
    restore_with(dir.path(), &all_with_mic, false, &backend)?;
    assert_eq!(
        *backend.visibility_calls.lock().unwrap(),
        vec![("{steam}".to_owned(), false)]
    );
    assert!(!has_pending_playback(dir.path()));

    // 3. Enumeration error during recovery preserves deferral (fail-closed).
    save(dir.path(), &journal)?;
    backend.visibility_calls.lock().unwrap().clear();
    *backend.active_playback.lock().unwrap() = Err("COM enumeration failed".into());
    assert!(restore_with(dir.path(), &all_with_mic, false, &backend).is_err());
    assert!(backend.visibility_calls.lock().unwrap().is_empty());
    assert!(has_pending_playback(dir.path()));

    // 4. Another active playback endpoint present while `{steam}` is still default: defer.
    *backend.active_playback.lock().unwrap() = Ok(vec![steam.clone(), usb_dac]);
    assert!(restore_with(dir.path(), &all_with_mic, false, &backend).is_err());
    assert!(backend.visibility_calls.lock().unwrap().is_empty());

    // 5. Non-headless journal (`had_no_playback_endpoints = false`, e.g. saved speakers
    // offline or legacy journal lacking the field) STILL defers even when `{steam}` is sole.
    let legacy_json = r#"{"before":["{speakers}","{speakers}","{speakers}"],"applied":"{steam}","format":null,"reenabled_endpoint":"{steam}"}"#;
    let legacy_journal: Journal = serde_json::from_str(legacy_json)?;
    assert!(!legacy_journal.had_no_playback_endpoints);
    save(dir.path(), &legacy_journal)?;
    *backend.active_playback.lock().unwrap() = Ok(vec![steam]);
    assert!(restore_with(dir.path(), &all_with_mic, false, &backend).is_err());
    assert!(backend.visibility_calls.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn crash_after_reenabling_disabled_sink_preserves_original_speakers_across_second_acquire()
-> Result<()> {
    let speakers = [
        Some("{hdmi-speakers}".to_owned()),
        Some("{hdmi-speakers}".to_owned()),
        Some("{hdmi-speakers}".to_owned()),
    ];

    // Case 1: Steam Streaming Speakers disabled -> re-enabled, then host crashes BEFORE
    // writing `applied` (journal has `applied: ""`, `reenabled_endpoint: Some("{steam}")`).
    let dir = tempfile::tempdir()?;
    let steam_disabled = steam_endpoint("{steam}");
    let _ = try_reenable_disabled_virtual_sink_with(
        dir.path(),
        &steam_disabled,
        None,
        &speakers,
        Default::default(),
        false,
        |_| Ok(()),
        |_, _| Ok(()),
        || Ok(vec![steam_disabled.clone()]),
        Duration::from_millis(50),
    )
    .map_err(|e| e.error)?;

    let pending_after_crash = pending(dir.path()).expect("pre-enable journal must be pending");
    assert!(pending_after_crash.applied.is_empty());
    assert_eq!(
        pending_after_crash.reenabled_endpoint.as_deref(),
        Some("{steam}")
    );
    assert_eq!(pending_after_crash.before, speakers);

    // Second stream acquire runs while `{hdmi-speakers}` is temporarily offline and Windows
    // made `{steam}` the default playback endpoint: `originals()` and `snapshot_defaults()`
    // MUST preserve `{hdmi-speakers}` instead of overwriting `before` with empty / `{steam}` (#322).
    let all_steam_only = [steam_disabled];
    let current_on_steam = [
        Some("{steam}".to_owned()),
        Some("{steam}".to_owned()),
        Some("{steam}".to_owned()),
    ];
    assert_eq!(
        snapshot_defaults(
            current_on_steam,
            Some(&pending_after_crash),
            &all_steam_only,
            None
        ),
        speakers
    );
    // Also preserved if Windows reports `None` for an offline role.
    assert_eq!(
        snapshot_defaults(
            [Some("{steam}".to_owned()), None, None],
            Some(&pending_after_crash),
            &all_steam_only,
            None
        ),
        speakers
    );
    // A role the user explicitly moved to another device keeps the user's choice.
    assert_eq!(
        snapshot_defaults(
            [
                Some("{steam}".to_owned()),
                Some("{steam}".to_owned()),
                Some("{usb-headset}".to_owned()),
            ],
            Some(&pending_after_crash),
            &all_steam_only,
            None
        ),
        [
            Some("{hdmi-speakers}".to_owned()),
            Some("{hdmi-speakers}".to_owned()),
            Some("{usb-headset}".to_owned()),
        ]
    );

    // Case 2: Custom third-party disabled virtual sink (`{vb-cable}`, NOT host-owned by name)
    // crashes right after re-enable with `applied: ""`: `originals()` treats
    // `reenabled_endpoint` as owned and STILL preserves `{hdmi-speakers}`!
    let custom_dir = tempfile::tempdir()?;
    let cable = user_sink_endpoint("{vb-cable}");
    let _ = try_reenable_disabled_virtual_sink_with(
        custom_dir.path(),
        &cable,
        None,
        &speakers,
        Default::default(),
        false,
        |_| Ok(()),
        |_, _| Ok(()),
        || Ok(vec![cable.clone()]),
        Duration::from_millis(50),
    )
    .map_err(|e| e.error)?;
    let custom_pending = pending(custom_dir.path()).expect("custom pre-enable journal pending");
    assert!(custom_pending.applied.is_empty());
    assert_eq!(
        custom_pending.reenabled_endpoint.as_deref(),
        Some("{vb-cable}")
    );
    let all_cable_only = [cable];
    let current_on_cable = [
        Some("{vb-cable}".to_owned()),
        Some("{vb-cable}".to_owned()),
        Some("{vb-cable}".to_owned()),
    ];
    assert_eq!(
        snapshot_defaults(
            current_on_cable,
            Some(&custom_pending),
            &all_cable_only,
            None
        ),
        speakers
    );
    Ok(())
}

#[test]
fn headless_custom_non_steam_sink_reacquisition_preserves_empty_baseline_and_redisables()
-> Result<()> {
    struct CustomHeadlessBackend {
        playback: Mutex<[Option<String>; 3]>,
        active_playback: Mutex<Vec<Endpoint>>,
        visibility_calls: Mutex<Vec<(String, bool)>>,
    }
    impl RestoreBackend for CustomHeadlessBackend {
        fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
            Ok(if flow == eRender {
                self.playback.lock().unwrap().clone()
            } else {
                Default::default()
            })
        }
        fn set_default(&self, id: &str, role: ERole) -> Result<()> {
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
        fn active_playback_endpoints(&self) -> Result<Vec<Endpoint>> {
            Ok(self.active_playback.lock().unwrap().clone())
        }
    }

    let dir = tempfile::tempdir()?;
    let cable = user_sink_endpoint("{vb-cable}");
    assert!(!cable.virtual_sink);
    assert!(!host_owned(std::slice::from_ref(&cable), "{vb-cable}"));

    // 1. First acquire on verified headless PC re-enables disabled custom sink `{vb-cable}`,
    //    recording `before: [None, None, None]` and `had_no_playback_endpoints: true`.
    let active = try_reenable_disabled_virtual_sink_with(
        dir.path(),
        &cable,
        None,
        &[None, None, None],
        Default::default(),
        true,
        |_| Ok(()),
        |_, _| Ok(()),
        || Ok(vec![cable.clone()]),
        Duration::from_millis(50),
    )
    .map_err(|e| e.error)?;
    assert_eq!(active.len(), 1);
    let pending_pre_apply = pending(dir.path()).expect("headless pre-enable journal pending");
    assert!(pending_pre_apply.had_no_playback_endpoints);
    assert_eq!(
        pending_pre_apply.reenabled_endpoint.as_deref(),
        Some("{vb-cable}")
    );
    assert_eq!(pending_pre_apply.before, [None, None, None]);

    // 2. Windows activates `{vb-cable}` and makes it default for all 3 roles. Reacquisition
    //    (both after pre-enable crash with `applied: ""` and with `applied: "{vb-cable}"`)
    //    MUST preserve `[None, None, None]` instead of promoting `{vb-cable}` to `before`.
    let current_on_cable = [
        Some("{vb-cable}".to_owned()),
        Some("{vb-cable}".to_owned()),
        Some("{vb-cable}".to_owned()),
    ];
    let all_cable_only = [cable.clone()];
    let reacquired_before = snapshot_defaults(
        current_on_cable.clone(),
        Some(&pending_pre_apply),
        &all_cable_only,
        None,
    );
    assert_eq!(
        reacquired_before,
        [None, None, None],
        "headless custom sink must not become its own restoration target"
    );

    let pending_applied = Journal {
        applied: "{vb-cable}".into(),
        ..pending_pre_apply
    };
    assert_eq!(
        snapshot_defaults(
            current_on_cable.clone(),
            Some(&pending_applied),
            &all_cable_only,
            None
        ),
        [None, None, None]
    );

    // A role the user moved to a real attached device keeps that real device while roles
    // still on `{vb-cable}` remain `None`.
    assert_eq!(
        snapshot_defaults(
            [
                Some("{vb-cable}".to_owned()),
                Some("{usb-dac}".to_owned()),
                Some("{vb-cable}".to_owned()),
            ],
            Some(&pending_applied),
            &all_cable_only,
            None,
        ),
        [None, Some("{usb-dac}".to_owned()), None]
    );

    // 3. Teardown with the reacquired journal cleanly re-disables `{vb-cable}` and clears
    //    `audio-recovery.json`.
    let reacquired_journal = Journal {
        before: reacquired_before,
        applied: "{vb-cable}".into(),
        reenabled_endpoint: Some("{vb-cable}".into()),
        had_no_playback_endpoints: true,
        ..Journal::default()
    };
    save(dir.path(), &reacquired_journal)?;
    let backend = CustomHeadlessBackend {
        playback: Mutex::new(current_on_cable),
        active_playback: Mutex::new(vec![cable]),
        visibility_calls: Mutex::new(Vec::new()),
    };
    restore_with(dir.path(), &all_cable_only, false, &backend)?;
    assert_eq!(
        *backend.visibility_calls.lock().unwrap(),
        vec![("{vb-cable}".to_owned(), false)]
    );
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}
