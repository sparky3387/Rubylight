//! Tests for virtual display, gamepad and USBip driver setup and repair.
use super::super::*;

#[test]
fn driver_reboot_exit_codes_are_successful_but_warnings_are_shown() {
    let mut notes = Vec::new();
    assert!(driver_result(3010, "", &mut notes, "display"));
    assert!(notes.is_empty());
    assert!(!driver_result(0, "", &mut notes, "gamepad"));
    assert!(!driver_result(
        0,
        "VIRTUAL_DISPLAY_DRIVER_WARNING",
        &mut notes,
        "display"
    ));
    assert_eq!(notes.len(), 1);
    assert!(!driver_result(1, "failed", &mut notes, "gamepad"));
    assert_eq!(notes.len(), 2);
    // The script's own reason reaches the note.
    driver_result(
        0,
        "WARNING: [SunshineVirtualDisplay] VIRTUAL_DISPLAY_DRIVER_WARNING: Optional virtual display driver setup did not complete.\nWARNING: [SunshineVirtualDisplay] Installer best-effort driver action failed: nefconc.exe failed with exit code 5.\n",
        &mut notes,
        "virtual display",
    );
    assert!(
        notes[2].starts_with(
            "The virtual display driver could not be set up: nefconc.exe failed with exit code 5."
        ),
        "{}",
        notes[2]
    );
    assert!(driver_result(
        1,
        "RESTART_REQUIRED\nUSBIP_DRIVER_WARNING: Restart Windows or repair USBip separately.",
        &mut notes,
        "USB audio and haptics",
    ));
    assert!(notes[3].contains("Run setup again with USB audio and haptics selected"));
    assert!(!notes[3].contains("when its service starts"));
}
#[test]
fn a_driver_script_past_the_deadline_is_not_reported_as_failed() {
    let late = anyhow::Error::from(system::StillRunning {
        program: "powershell.exe".into(),
        seconds: 600,
    });
    let note = driver_error_note(&late, "USB audio and haptics");
    assert!(
        note.starts_with(
            "The USB audio and haptics driver was still being set up after 600 s and goes on in the background."
        ),
        "{note}"
    );
    assert!(!note.contains("could not"), "{note}");
    // The task's own log is removed at the deadline, so its result
    // never reaches the setup log.
    assert!(!note.contains("setup log"), "{note}");
    let late = late.context("waiting for the task");
    assert!(driver_error_note(&late, "virtual gamepad").contains("still being set up"));
    let failed = anyhow::anyhow!("creating the setup task failed (1)");
    assert_eq!(
        driver_error_note(&failed, "virtual gamepad"),
        "The virtual gamepad driver could not be set up: creating the setup task failed (1)"
    );
}

#[test]
fn a_pc_that_refuses_the_locally_signed_driver_gets_a_note_naming_why() {
    let mut notes = Vec::new();
    let output = "WARNUNG: [RubylightVirtualDisplay] DRIVER_UNSUPPORTED: This PC refuses a display driver signed on the PC (Smart App Control is on). A signed Rubylight release installs it; until then streams use a physical display.\n";
    assert!(!driver_result(0, output, &mut notes, "virtual display"));
    assert_eq!(
        notes,
        [
            "The virtual display driver was not installed: This PC refuses a display driver signed on the PC (Smart App Control is on). A signed Rubylight release installs it; until then streams use a physical display."
        ]
    );
}
#[test]
fn libvirtualdisplay_goes_only_once_rubylights_device_runs() {
    assert!(libvirtualdisplay_replaced(false, false, false));
    // Smart App Control, S mode, App Control or a failed install: the
    // driver step added a note, and the old driver stays.
    let mut notes = Vec::new();
    let refused = "WARNING: [RubylightVirtualDisplay] DRIVER_UNSUPPORTED: Smart App Control is on, and it refuses a display driver signed on this PC, so streams use a physical display.\n";
    let restart = driver_result(0, refused, &mut notes, "virtual display");
    assert!(!libvirtualdisplay_replaced(
        false,
        !notes.is_empty(),
        restart
    ));
    let mut notes = Vec::new();
    let failed = "WARNING: [RubylightVirtualDisplay] DRIVER_WARNING: Rubylight display driver setup did not complete.\nWARNING: [RubylightVirtualDisplay] Installer best-effort driver action failed: Windows did not start the display driver (Error, problem 31)\n";
    let restart = driver_result(0, failed, &mut notes, "virtual display");
    assert!(!libvirtualdisplay_replaced(
        false,
        !notes.is_empty(),
        restart
    ));
    // Installed, but the device starts only after a restart.
    let mut notes = Vec::new();
    let restart = driver_result(3010, "RESTART_REQUIRED\n", &mut notes, "virtual display");
    assert!(!libvirtualdisplay_replaced(
        false,
        !notes.is_empty(),
        restart
    ));
}
/// A kept host may still use SudoVDA: its driver and HDR layer stay
/// through every run, even with Rubylight's own device up and running.
#[test]
fn side_by_side_never_replaces_libvirtualdisplay() {
    assert!(!libvirtualdisplay_replaced(true, false, false));
    let display_step = include_str!("../drivers.rs")
        .split("fn display_step(")
        .nth(1)
        .and_then(|rest| rest.split("/// The installer of").next())
        .unwrap();
    assert!(display_step.contains("detect::side_by_side()"));
}

/// Rubylight's own virtual gamepad driver fails or gets refused -> becomes a setup note,
/// and the earlier gamepad driver stays installed until replacement succeeds without reboot.
#[test]
fn a_failed_rubylight_gamepad_install_becomes_a_setup_note() {
    let mut notes = Vec::new();
    let output = "WARNING: [RubylightVirtualGamepad] DRIVER_WARNING: Rubylight virtual gamepad driver setup did not complete.\nWARNING: [RubylightVirtualGamepad] Installer best-effort driver action failed: pnputil /add-driver failed with exit code 5\n";
    assert!(!driver_result(0, output, &mut notes, "virtual gamepad"));
    assert_eq!(
        notes,
        [
            "The virtual gamepad driver could not be set up: pnputil /add-driver failed with exit code 5 The Rubylight service tries again within a day, or run \"butterpollo-setup.exe --repair-drivers --now\" in an administrator shell; the setup log has the details."
        ]
    );
    assert!(!libvirtualdisplay_replaced(false, true, false));
    assert!(!libvirtualdisplay_replaced(false, false, true));
    assert!(!libvirtualdisplay_replaced(true, false, false));
    assert!(libvirtualdisplay_replaced(false, false, false));
}

#[test]
fn a_failed_libvirtualgamepad_removal_is_a_note_about_removing_it() {
    use crate::libvirtualdisplay::Removal;
    let failed = Removal {
        restart: false,
        error: Some(anyhow::anyhow!(
            "pnputil /delete-driver oem9.inf /uninstall /force failed with exit code 5"
        )),
    };
    assert_eq!(
        driver_removal_note(&failed, LIBVIRTUALGAMEPAD).as_deref(),
        Some(
            "The earlier virtual gamepad driver could not be removed: pnputil /delete-driver oem9.inf /uninstall /force failed with exit code 5 Setup tries again when it next runs; the setup log has the details."
        )
    );
    let later = Removal {
        restart: true,
        error: None,
    };
    assert_eq!(driver_removal_note(&later, LIBVIRTUALGAMEPAD), None);
}
#[test]
fn a_failed_libvirtualdisplay_removal_is_a_note_about_removing_it() {
    use crate::libvirtualdisplay::Removal;
    let failed = Removal {
        restart: false,
        error: Some(anyhow::anyhow!(
            "pnputil /delete-driver oem7.inf /uninstall /force failed with exit code 5"
        )),
    };
    assert_eq!(
        libvirtualdisplay_note(&failed).as_deref(),
        Some(
            "The old libvirtualdisplay driver could not be removed: pnputil /delete-driver oem7.inf /uninstall /force failed with exit code 5 Setup tries again when it next runs; the setup log has the details."
        )
    );
    // A display still in use goes at the next restart, without a note.
    let later = Removal {
        restart: true,
        error: None,
    };
    assert_eq!(libvirtualdisplay_note(&later), None);
}
#[test]
fn a_failed_rubylight_display_install_becomes_a_setup_note() {
    let mut notes = Vec::new();
    let output = "WARNING: [RubylightVirtualDisplay] DRIVER_WARNING: Rubylight display driver setup did not complete.\nWARNING: [RubylightVirtualDisplay] Installer best-effort driver action failed: pnputil /add-driver failed with exit code 5\n";
    assert!(!driver_result(0, output, &mut notes, "Rubylight display"));
    assert_eq!(
        notes,
        [
            "The Rubylight display driver could not be set up: pnputil /add-driver failed with exit code 5 The Rubylight service tries again within a day, or run \"butterpollo-setup.exe --repair-drivers --now\" in an administrator shell; the setup log has the details."
        ]
    );
    let mut notes = Vec::new();
    assert!(driver_result(
        0,
        "RESTART_REQUIRED\n",
        &mut notes,
        "Rubylight display"
    ));
    assert!(notes.is_empty());
}
#[test]
fn the_repair_record_reads_old_and_unreadable_files() {
    use Driver::*;
    let read = |text: &str| read_record(Some(text.as_bytes()));
    // Missing, unreadable or not an object: nothing holds a repair back.
    for record in [
        read_record(None),
        read("not json"),
        read("null"),
        read("[1]"),
    ] {
        assert_eq!(record, serde_json::json!({}));
        for driver in Driver::ALL {
            assert_eq!(
                repair_skipped(&record, driver, "7.0.0", 100, RepairRun::Service),
                None
            );
        }
    }
    // What setups before the gamepad driver's entry wrote: the display
    // driver's at the top level, and nothing for the gamepad driver.
    let declined = read(r#"{"declined":true}"#);
    assert!(repair_skipped(&declined, Display, "7.0.0", 100, RepairRun::Service).is_some());
    assert_eq!(
        repair_skipped(&declined, Gamepad, "7.0.0", 100, RepairRun::Service),
        None
    );
    let tried = read(r#"{"version":"7.0.0","unix":86400}"#);
    assert!(repair_skipped(&tried, Display, "7.0.0", 86_460, RepairRun::Service).is_some());
    assert_eq!(
        repair_skipped(&tried, Gamepad, "7.0.0", 86_460, RepairRun::Service),
        None
    );
    // The gamepad driver's attempt keeps the display driver's entry where
    // those setups read it, and the other way round.
    let both = record_attempt(tried, Gamepad, "7.0.0", 90_000);
    assert_eq!(
        both,
        serde_json::json!({"version":"7.0.0","unix":86400,"gamepad":{"version":"7.0.0","unix":90000}})
    );
    let both = record_attempt(both, Display, "7.0.1", 95_000);
    assert_eq!(both["version"], "7.0.1");
    assert_eq!(both["gamepad"]["unix"], 90_000);
    // A repair a person asked for ends the choice to leave a driver out.
    let display = record_attempt(declined, Display, "7.0.0", 1);
    assert!(display.get("declined").is_none());
    let gamepad = record_attempt(
        read(r#"{"declined":true,"gamepad":{"declined":true}}"#),
        Gamepad,
        "7.0.0",
        1,
    );
    assert_eq!(gamepad["declined"], true);
    assert!(gamepad["gamepad"].get("declined").is_none());
}
#[test]
fn each_driver_is_repaired_once_a_day_per_version_on_its_own() {
    use Driver::*;
    let day = 86_400;
    let version = "2.0.0-rc.27";
    let skipped = |record: &serde_json::Value, driver, now| {
        repair_skipped(record, driver, version, now, RepairRun::Service)
    };
    // The service's run at second `day` repairs the display driver.
    let mut record = read_record(None);
    assert_eq!(skipped(&record, Display, day), None);
    record = record_attempt(record, Display, version, day);
    // The same day the display driver waits, the gamepad driver does not.
    assert!(skipped(&record, Display, day + 60).is_some());
    assert_eq!(skipped(&record, Gamepad, day + 60), None);
    record = record_attempt(record, Gamepad, version, day + 60);
    assert!(skipped(&record, Gamepad, day + 120).is_some());
    // A day after each attempt, each may go again, on its own clock.
    assert_eq!(skipped(&record, Display, 2 * day), None);
    assert!(skipped(&record, Gamepad, 2 * day).is_some());
    assert_eq!(skipped(&record, Gamepad, 2 * day + 60), None);
    // A new version may try again the same day.
    for driver in Driver::ALL {
        assert_eq!(
            repair_skipped(
                &record,
                driver,
                "2.0.0-rc.28",
                day + 120,
                RepairRun::Service
            ),
            None
        );
    }
    // A person running --repair-drivers --now is never held back by an
    // automatic attempt that failed earlier the same day, nor by a choice
    // made at install; --repair is not held back by the day either, but
    // keeps a driver left out at install out.
    let declined = read_record(Some(
        &br#"{"declined":true,"gamepad":{"declined":true}}"#[..],
    ));
    for driver in Driver::ALL {
        for record in [&record, &declined] {
            assert_eq!(
                repair_skipped(record, driver, version, day + 120, RepairRun::ByHand),
                None
            );
        }
        assert_eq!(
            repair_skipped(&record, driver, version, day + 120, RepairRun::Repair),
            None
        );
        for run in [RepairRun::Service, RepairRun::Repair] {
            assert!(
                repair_skipped(&declined, driver, version, day, run)
                    .unwrap()
                    .contains("left out with --no-")
            );
        }
    }
}
#[test]
fn an_installation_records_only_the_drivers_it_left_out() {
    use Driver::*;
    assert_eq!(choices(true, true), None);
    let display = choices(false, true).unwrap();
    assert_eq!(display, serde_json::json!({"declined":true}));
    let gamepad = choices(true, false).unwrap();
    for (record, left_out) in [
        (display, [true, false]),
        (gamepad, [false, true]),
        (choices(false, false).unwrap(), [true, true]),
    ] {
        for (driver, left_out) in [Display, Gamepad].into_iter().zip(left_out) {
            let skipped = repair_skipped(&record, driver, "7.0.0", 1, RepairRun::Service);
            assert_eq!(skipped.is_some(), left_out, "{record} {driver:?}");
            // An in-app update reads the same choice and leaves the driver out too.
            assert_eq!(declined(&record, driver), left_out, "{record} {driver:?}");
        }
    }
    assert_eq!(Driver::parse("Gamepad"), Some(Gamepad));
    assert_eq!(Driver::parse("display"), Some(Display));
    assert_eq!(Driver::parse("usbip"), None);
}
#[test]
fn the_driver_record_is_written_and_read_back_whole() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join(REPAIR_RECORD);
    for (display, gamepad) in [(false, true), (true, false), (false, false)] {
        let record = choices(display, gamepad).unwrap();
        write_record(&path, &record).unwrap();
        let read = read_record(std::fs::read(&path).ok().as_deref());
        assert_eq!(declined(&read, Driver::Display), !display);
        assert_eq!(declined(&read, Driver::Gamepad), !gamepad);
    }
    // Written over in place, and no temp file left beside it.
    let names: Vec<_> = std::fs::read_dir(profile.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(REPAIR_RECORD)]);
}
#[test]
fn the_unattended_repair_needs_a_positive_idle_answer() {
    let idle = |counts: [&str; 3]| {
        Ok(format!(
            "<RustHostVersion>7.9.0</RustHostVersion><RustHostSessionCount>{}</RustHostSessionCount><RustHostPendingSessionCount>{}</RustHostPendingSessionCount><RustHostApplicationActive>{}</RustHostApplicationActive>",
            counts[0], counts[1], counts[2]
        ))
    };
    let refused = |answer: std::io::Result<String>, running| {
        ensure_idle_positive(&answer, || running, false).is_err()
    };
    assert!(!refused(idle(["0", "0", "0"]), true));
    // A stream, a queued launch or a running app.
    assert!(refused(idle(["1", "0", "0"]), true));
    assert!(refused(idle(["0", "1", "0"]), true));
    assert!(refused(idle(["0", "0", "1"]), true));
    // A LAN caller sees blank counts, an old host none: it may stream.
    assert!(refused(idle(["", "", ""]), false));
    assert!(refused(idle(["0", "0", ""]), false));
    assert!(refused(Ok("<root/>".into()), false));
    assert!(refused(Ok(String::new()), false));
    // No answer: busy while a host process runs, idle when none does.
    let silent = || Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
    assert!(refused(silent(), true));
    assert!(!refused(silent(), false));
    // --now refuses the same streams and a host that runs but is silent,
    // but takes blank counts on a real Rust host (a LAN bind_address blanks
    // them for this PC too), which would otherwise leave that host unrepairable.
    let by_hand = |answer: std::io::Result<String>, running| {
        ensure_idle_positive(&answer, || running, true).is_err()
    };
    assert!(by_hand(idle(["1", "0", "0"]), true));
    assert!(by_hand(idle(["0", "1", "0"]), true));
    assert!(by_hand(idle(["0", "0", "1"]), true));
    assert!(by_hand(idle(["1", "", ""]), true));
    assert!(by_hand(silent(), true));
    assert!(!by_hand(silent(), false));
    assert!(!by_hand(idle(["0", "0", "0"]), true));
    assert!(!by_hand(idle(["", "", ""]), true));
    assert!(!by_hand(idle(["0", "0", ""]), true));
    // Install/update safety (`check_idle`) still treats blank Rust host counts as busy.
    assert!(check_idle(idle(["", "", ""]).as_deref().unwrap()).is_err());
}

#[test]
fn repair_drivers_now_accepts_lan_bound_rust_host_with_blank_counts() -> Result<()> {
    use std::io::{Read, Write};

    let profile = tempfile::tempdir()?;
    std::fs::write(
        profile.path().join("sunshine.conf"),
        "bind_address = 192.168.1.50\nport = 47989\n",
    )?;
    assert_eq!(
        probe(profile.path()),
        "192.168.1.50:47989"
            .parse::<std::net::SocketAddr>()
            .unwrap()
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        let bodies = [
            "HTTP/1.1 200 OK\r\n\r\n<root><RustHostVersion>7.9.0</RustHostVersion><RustHostSessionCount></RustHostSessionCount><RustHostPendingSessionCount></RustHostPendingSessionCount><RustHostApplicationActive></RustHostApplicationActive></root>",
            "HTTP/1.1 200 OK\r\n\r\n<root><RustHostVersion>7.9.0</RustHostVersion><RustHostSessionCount>1</RustHostSessionCount><RustHostPendingSessionCount></RustHostPendingSessionCount><RustHostApplicationActive></RustHostApplicationActive></root>",
        ];
        for body in bodies {
            let (mut socket, _) = listener.accept()?;
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte)?;
                request.push(byte[0]);
            }
            socket.write_all(body.as_bytes())?;
        }
        Ok(())
    });

    let lan_blank = serverinfo(address);
    assert!(ensure_idle_positive(&lan_blank, || true, RepairRun::Service.by_hand()).is_err());
    ensure_idle_positive(&lan_blank, || true, RepairRun::ByHand.by_hand())?;
    ensure_idle_positive(&lan_blank, || true, RepairRun::Repair.by_hand())?;

    let lan_busy = serverinfo(address);
    assert!(ensure_idle_positive(&lan_busy, || true, RepairRun::ByHand.by_hand()).is_err());

    server.join().unwrap()?;
    Ok(())
}
#[test]
fn only_sharing_violations_count_as_driver_lock_contention() {
    // ERROR_SHARING_VIOLATION (32) and ERROR_LOCK_VIOLATION (33) mean a live holder.
    assert!(lock_contended(&std::io::Error::from_raw_os_error(32)));
    assert!(lock_contended(&std::io::Error::from_raw_os_error(33)));
    // Anything else (missing folder, permissions) must fail at once, not spin.
    assert!(!lock_contended(&std::io::Error::from_raw_os_error(3)));
    assert!(!lock_contended(&std::io::Error::from_raw_os_error(5)));
}
#[test]
fn a_repair_that_finds_the_driver_lock_taken_does_not_report_success() {
    // The service's run waits for the service to be restarted and asks
    // again; a person is told nothing was repaired.
    assert!(!when_locked(false).unwrap());
    let error = when_locked(true).unwrap_err().to_string();
    assert_eq!(
        error,
        "Setup is installing the drivers right now; try again when it finishes."
    );
}
#[test]
fn only_a_drivers_own_notes_fail_the_repair() {
    let notes = [
        "The virtual display driver could not be set up: pnputil failed".to_owned(),
        "The old libvirtualdisplay driver could not be removed: busy".to_owned(),
        "The virtual gamepad driver could not be set up: pnputil failed".to_owned(),
    ];
    // The display step added the first one: that is the failure.
    assert_eq!(step_notes(&notes, 0, 1), &notes[..1]);
    // Only the removal warned: the driver is repaired, the note stays.
    assert!(step_notes(&notes, 1, 0).is_empty());
    // The gamepad step, after both of the display step's.
    assert_eq!(step_notes(&notes, 2, 1), &notes[2..]);
    assert!(step_notes(&[], 0, 0).is_empty());
    assert!(step_notes(&notes, 5, 2).is_empty());
}
#[test]
fn a_person_is_told_which_drivers_were_set_up_again() {
    use Driver::*;
    let told = |repaired: Vec<Driver>, restart| {
        DriverRepair {
            restart,
            repaired,
            skipped: Vec::new(),
        }
        .text()
    };
    let skipped = DriverRepair {
        restart: false,
        repaired: Vec::new(),
        skipped: vec![Display],
    }
    .text();
    assert_eq!(
        skipped,
        "No driver was set up again. The virtual display driver was skipped: Windows does not support it, so streams use a physical display."
    );
    assert!(
        !skipped.contains("The virtual display driver was set up again"),
        "{skipped}"
    );
    assert!(!skipped.contains("drivers were set up again"), "{skipped}");
    // One driver repaired and the other skipped as unsupported: both are told.
    assert_eq!(
        DriverRepair {
            restart: false,
            repaired: vec![Gamepad],
            skipped: vec![Display],
        }
        .text(),
        "The virtual gamepad driver was set up again. The virtual display driver was skipped: Windows does not support it, so streams use a physical display."
    );
    assert_eq!(
        told(vec![Display], false),
        "The virtual display driver was set up again."
    );
    assert_eq!(
        told(vec![Gamepad], true),
        "The virtual gamepad driver was set up again. Windows must restart to finish."
    );
    assert_eq!(
        told(vec![Display, Gamepad], false),
        "The virtual display and gamepad drivers were set up again."
    );
    assert!(told(Vec::new(), false).contains("left out at install stays out"));
}
#[test]
fn driver_repair_rejects_reparse_points_under_install_and_drivers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let install = root.path().join("Rubylight");
    let display_dir = install.join("drivers").join("rubylight-display");
    std::fs::create_dir_all(&display_dir)?;
    std::fs::write(display_dir.join("install-local.ps1"), b"# ok\n")?;
    verify_drivers_tree(&install)?;

    let outside = root.path().join("outside");
    std::fs::create_dir_all(&outside)?;
    std::fs::write(outside.join("install-local.ps1"), b"# evil\n")?;

    let make_junction = |link: &Path, target: &Path| -> Result<()> {
        let (code, output) = system::run(
            &system::system32("cmd.exe"),
            &[
                "/c",
                "mklink",
                "/J",
                &link.display().to_string(),
                &target.display().to_string(),
            ],
            Duration::from_secs(10),
        )?;
        anyhow::ensure!(code == 0, "mklink failed ({code}): {output}");
        Ok(())
    };

    // A junction inside install\drivers (e.g. drivers\rubylight-gamepad) is refused.
    let gamepad_link = install.join("drivers").join("rubylight-gamepad");
    make_junction(&gamepad_link, &outside)?;
    let error = verify_drivers_tree(&install).unwrap_err();
    assert!(format!("{error:#}").contains("reparse point"), "{error:#}");
    std::fs::remove_dir(&gamepad_link)?;
    verify_drivers_tree(&install)?;

    // A junction replacing install\drivers itself is refused.
    std::fs::remove_dir_all(install.join("drivers"))?;
    let drivers_link = install.join("drivers");
    make_junction(&drivers_link, &outside)?;
    let error = verify_drivers_tree(&install).unwrap_err();
    assert!(format!("{error:#}").contains("reparse point"), "{error:#}");
    std::fs::remove_dir(&drivers_link)?;

    // A junction as install itself is refused.
    let install_link = root.path().join("InstallLink");
    make_junction(&install_link, &outside)?;
    let error = verify_drivers_tree(&install_link).unwrap_err();
    assert!(format!("{error:#}").contains("reparse point"), "{error:#}");
    std::fs::remove_dir(&install_link)?;

    // Verify repair_drivers_in runs prepare_install and verify_drivers_tree before scripts.
    let source = include_str!("../driver_repair.rs");
    let repair_fn = source.split("fn repair_drivers_in(").nth(1).unwrap();
    let prepare_install = repair_fn.find("super::prepare_install(install)").unwrap();
    let verify_tree = repair_fn.find("verify_drivers_tree(install)").unwrap();
    let display_call = repair_fn.find("display_step_outcome(install").unwrap();
    assert!(prepare_install < display_call);
    assert!(verify_tree < display_call);
    Ok(())
}
#[test]
fn in_place_upgrade_commits_driver_choices_only_after_update_succeeds() {
    let source = include_str!("../../install.rs");
    let updating = source.rsplit("if updating {").next().unwrap();
    let updating = updating.split("return Ok(Outcome").next().unwrap();
    let run_pos = updating.find("crate::update::run(").unwrap();
    let remember_pos = updating.find("remember_driver_choice(").unwrap();
    assert!(
        run_pos < remember_pos,
        "remember_driver_choice must run only after update::run succeeds"
    );
}
#[test]
fn virtual_display_driver_is_gated_on_windows_11_23h2_build_22631() {
    for old in [Some(19045), Some(22000), Some(22621), Some(22630)] {
        assert!(!system::virtual_display_supported(old), "{old:?}");
        assert_eq!(
            crate::repair::repairable_drivers(old),
            vec![Driver::Gamepad]
        );
    }
    for supported in [Some(22631), Some(26100), None] {
        assert!(
            system::virtual_display_supported(supported),
            "{supported:?}"
        );
        assert_eq!(
            crate::repair::repairable_drivers(supported),
            vec![Driver::Display, Driver::Gamepad]
        );
    }
    let temp = tempfile::tempdir().unwrap();
    let mut notes = Vec::new();
    crate::ui::progress("test", "test", true, move |progress| {
        // Below 23H2 the step is a reported skip now, not a silent one:
        // one note carrying the install script's own words.
        assert_eq!(
            display_step_for_build(temp.path(), &progress, &mut notes, Some(19045)),
            (false, 1)
        );
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("requires Windows 11 23H2 or later (IddCx 1.10, build 22631; this PC is on build 19045), so streams use a physical display."),
            "{}",
            notes[0]
        );
        assert!(!rubylight_display_driver_for_build(
            temp.path(),
            &progress,
            &mut notes,
            Some(22621)
        ));
        assert_eq!(notes.len(), 2, "{notes:?}");
    });
}
#[test]
fn vdisplay_and_vgamepad_driver_contracts_stay_enforced() {
    let vdisplay_script = include_str!("../../../../drivers/rubylight-vdisplay/install-local.ps1");
    assert!(vdisplay_script.contains("$minBuild = 22631"));
    let install_fn = vdisplay_script
        .split("function Install-Package")
        .nth(1)
        .unwrap();
    let uninstall_check = install_fn.find("if ($Uninstall)").unwrap();
    let build_check = install_fn
        .find("if ($null -ne $build -and $build -lt $minBuild)")
        .unwrap();
    let sig_check = install_fn
        .find("Get-AuthenticodeSignature -LiteralPath $catalog")
        .unwrap();
    assert!(uninstall_check < build_check && build_check < sig_check);
    assert!(vdisplay_script.contains("if (-not $addRestart -and (Get-CurrentPackage) -ne $ours)"));
    assert!(
        vdisplay_script
            .contains("if (-not $addRestart -and (-not $device -or $device.Status -ne 'OK'))")
    );
    assert!(
        vdisplay_script
            .contains("Remove-ItemProperty $state Problem -ErrorAction SilentlyContinue")
    );

    let callbacks = include_str!("../../../../drivers/rubylight-vdisplay/driver/src/callbacks.rs");
    let target_modes = callbacks
        .split("unsafe fn fill_target_modes")
        .nth(1)
        .unwrap();
    let target_modes = target_modes
        .split("pub unsafe extern \"C\" fn monitor_query_modes")
        .next()
        .unwrap();
    assert!(target_modes.contains("STATUS_BUFFER_TOO_SMALL"));
    assert!(target_modes.contains("if in_count < count"));

    let entry = include_str!("../../../../drivers/rubylight-vgamepad/driver/src/entry.rs");
    assert!(entry.contains("WdfIoQueueDispatchParallel"));
    assert!(entry.contains("NumberOfPresentedRequests"));
    assert!(!entry.contains("WdfIoQueueDispatchSequential"));
    let device = include_str!("../../../../drivers/rubylight-vgamepad/driver/src/device.rs");
    assert!(device.contains("control_lock: Mutex<()>"));
    for fn_name in [
        "fn on_file_cleanup(",
        "fn ioctl_create_controller(",
        "fn ioctl_destroy_controller(",
    ] {
        let body = device.split(fn_name).nth(1).unwrap();
        let body = body.split("\n    }").next().unwrap();
        assert!(body.contains("lifetime_gate.read()"), "{fn_name}");
        assert!(body.contains("control_lock.lock()"), "{fn_name}");
        assert!(!body.contains("lifetime_gate.write()"), "{fn_name}");
    }
}

#[test]
fn repair_record_is_written_only_for_executed_driver_steps() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let record_path = temp.path().join(REPAIR_RECORD);
    let now = 1_700_000_000;
    let version = "1.0.0";

    // Task creation / launch failure (`executed: false`) must NOT write `driver-repair.json`,
    // otherwise the 24-hour service self-repair cooldown locks out retries (`G0-P1-CODE28-DRIVERS`).
    let err = run_repair_steps(
        &record_path,
        &[Driver::Gamepad],
        serde_json::Value::default(),
        version,
        now,
        |_, notes| {
            notes.push("The virtual gamepad driver could not be set up: creating the setup task failed (1)".into());
            DriverStepOutcome {
                restart: false,
                own_notes: 1,
                executed: false,
                unsupported: false,
            }
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("creating the setup task failed"));
    assert!(
        !record_path.exists(),
        "failed task creation must not write driver-repair.json"
    );

    // Once `run_as_system` actually executes the script (`executed: true`), `driver-repair.json`
    // is written after execution so service polling keeps its 24h cooldown per version.
    let repair = run_repair_steps(
        &record_path,
        &[Driver::Gamepad],
        serde_json::Value::default(),
        version,
        now,
        |_, _| DriverStepOutcome {
            restart: false,
            own_notes: 0,
            executed: true,
            unsupported: false,
        },
    )?;
    assert_eq!(repair.repaired, vec![Driver::Gamepad]);
    let saved = read_record(std::fs::read(&record_path).ok().as_deref());
    assert_eq!(
        repair_skipped(
            &saved,
            Driver::Gamepad,
            version,
            now + 60,
            RepairRun::Service
        ),
        Some("this version already tried today")
    );
    Ok(())
}
#[test]
fn an_unsupported_display_driver_is_a_reported_skip_not_a_repair() -> Result<()> {
    // Below IddCx 1.10 no script executes: the step must not count as
    // repaired, must not start the daily cooldown, and must say it was
    // skipped rather than reporting success.
    let temp = tempfile::tempdir()?;
    let record_path = temp.path().join(REPAIR_RECORD);
    let repair = run_repair_steps(
        &record_path,
        &[Driver::Display],
        serde_json::Value::default(),
        "1.0.0",
        1_700_000_000,
        |_, notes| {
            notes.push(
                "The virtual display driver was not installed: requires Windows 11 23H2".to_owned(),
            );
            DriverStepOutcome {
                restart: false,
                own_notes: 1,
                executed: false,
                unsupported: true,
            }
        },
    )?;
    assert!(repair.repaired.is_empty(), "{repair:?}");
    assert_eq!(repair.skipped, vec![Driver::Display]);
    let text = repair.text();
    assert_eq!(
        text,
        "No driver was set up again. The virtual display driver was skipped: Windows does not support it, so streams use a physical display."
    );
    assert!(
        !text.contains("The virtual display driver was set up again"),
        "{text}"
    );
    assert!(!record_path.exists(), "a skip writes no repair record");
    Ok(())
}

#[test]
fn gamepad_post_install_restarts_and_settles_when_driver_package_changed_in_place() {
    use std::collections::VecDeque;

    let before = GamepadDeviceSnapshot {
        instance_id: r"ROOT\SYSTEM\0002".into(),
        driver_key: Some(r"{4d36e97d-e325-11ce-bfc1-08002be10318}\0010".into()),
        started: true,
        disabled: false,
        restart_required: false,
        interface_present: true,
    };
    let after_upgrade = GamepadDeviceSnapshot {
        instance_id: r"ROOT\SYSTEM\0002".into(),
        driver_key: Some(r"{4d36e97d-e325-11ce-bfc1-08002be10318}\0011".into()),
        started: true,
        disabled: false,
        restart_required: false,
        interface_present: true,
    };
    assert_eq!(
        gamepad_post_install_action(Some(&before), Some(&after_upgrade)),
        GamepadPostInstallAction::RestartAndSettle(r"ROOT\SYSTEM\0002".into())
    );

    let mut snapshots = VecDeque::from([
        Some(after_upgrade.clone()),
        Some(GamepadDeviceSnapshot {
            started: false,
            interface_present: false,
            ..after_upgrade.clone()
        }),
        Some(GamepadDeviceSnapshot {
            started: true,
            interface_present: false,
            ..after_upgrade.clone()
        }),
        Some(after_upgrade),
    ]);
    let mut restarted = Vec::new();
    let mut sleeps = 0usize;
    let outcome = settle_gamepad_device_with(
        Some(&before),
        || snapshots.pop_front().flatten(),
        |id| {
            restarted.push(id.to_owned());
            Ok(0)
        },
        |_| sleeps += 1,
        Duration::from_secs(5),
        Duration::from_millis(500),
    );
    assert_eq!(outcome, SettleOutcome::Ready);
    assert_eq!(restarted, vec![r"ROOT\SYSTEM\0002".to_owned()]);
    assert_eq!(sleeps, 2);
}

#[test]
fn gamepad_post_install_propagates_pending_restart_from_devnode_or_pnputil_3010() {
    let before = GamepadDeviceSnapshot {
        instance_id: r"ROOT\SYSTEM\0002".into(),
        driver_key: Some(r"{4d36e97d-e325-11ce-bfc1-08002be10318}\0010".into()),
        started: true,
        disabled: false,
        restart_required: false,
        interface_present: true,
    };
    let pending_reboot = GamepadDeviceSnapshot {
        restart_required: true,
        ..before.clone()
    };
    assert_eq!(
        gamepad_post_install_action(Some(&before), Some(&pending_reboot)),
        GamepadPostInstallAction::RestartRequired
    );
    let mut restarted = false;
    assert_eq!(
        settle_gamepad_device_with(
            Some(&before),
            || Some(pending_reboot.clone()),
            |_| {
                restarted = true;
                Ok(0)
            },
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        ),
        SettleOutcome::RestartRequired
    );
    assert!(!restarted);

    let upgraded = GamepadDeviceSnapshot {
        driver_key: Some(r"{4d36e97d-e325-11ce-bfc1-08002be10318}\0011".into()),
        ..before.clone()
    };
    assert_eq!(
        settle_gamepad_device_with(
            Some(&before),
            || Some(upgraded.clone()),
            |_| Ok(3010),
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        ),
        SettleOutcome::RestartRequired
    );
}

#[test]
fn gamepad_post_install_skips_restart_when_unchanged_and_already_settled_or_disabled() {
    let settled = GamepadDeviceSnapshot {
        instance_id: r"ROOT\SYSTEM\0002".into(),
        driver_key: Some(r"{4d36e97d-e325-11ce-bfc1-08002be10318}\0010".into()),
        started: true,
        disabled: false,
        restart_required: false,
        interface_present: true,
    };
    assert_eq!(
        gamepad_post_install_action(Some(&settled), Some(&settled)),
        GamepadPostInstallAction::Ready
    );
    let disabled = GamepadDeviceSnapshot {
        started: false,
        disabled: true,
        interface_present: false,
        ..settled.clone()
    };
    assert_eq!(
        gamepad_post_install_action(Some(&settled), Some(&disabled)),
        GamepadPostInstallAction::None
    );
    let mut restarted = false;
    assert_eq!(
        settle_gamepad_device_with(
            Some(&settled),
            || Some(settled.clone()),
            |_| {
                restarted = true;
                Ok(0)
            },
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        ),
        SettleOutcome::Ready
    );
    assert!(!restarted);
    assert_eq!(
        settle_gamepad_device_with(
            Some(&settled),
            || Some(disabled.clone()),
            |_| {
                restarted = true;
                Ok(0)
            },
            |_| {},
            Duration::from_secs(5),
            Duration::from_millis(500),
        ),
        SettleOutcome::Unconfirmed
    );
    assert!(!restarted);
}

#[test]
fn gamepad_settle_returns_unconfirmed_on_timeout_or_missing_devnode_and_gates_legacy_removal() {
    let before = GamepadDeviceSnapshot {
        instance_id: r"ROOT\SYSTEM\0002".into(),
        driver_key: Some(r"{4d36e97d-e325-11ce-bfc1-08002be10318}\0010".into()),
        started: true,
        disabled: false,
        restart_required: false,
        interface_present: true,
    };

    // 1. Missing post-install devnode -> Unconfirmed (NOT Ready).
    assert_eq!(
        settle_gamepad_device_with(
            Some(&before),
            || None,
            |_| unreachable!("must not restart a missing devnode"),
            |_| {},
            Duration::from_secs(2),
            Duration::from_millis(500),
        ),
        SettleOutcome::Unconfirmed
    );

    // 2. Settle timeout while interface never becomes present -> Unconfirmed (NOT Ready).
    let unsettled = GamepadDeviceSnapshot {
        interface_present: false,
        ..before.clone()
    };
    let mut sleeps = 0usize;
    assert_eq!(
        settle_gamepad_device_with(
            Some(&before),
            || Some(unsettled.clone()),
            |_| unreachable!("WaitToSettle should not restart"),
            |_| sleeps += 1,
            Duration::from_secs(1),
            Duration::from_millis(500),
        ),
        SettleOutcome::Unconfirmed
    );
    assert_eq!(sleeps, 2);

    // 3. Legacy gamepad removal policy across all 3 tri-state outcomes:
    //    only Ready removes legacy; Unconfirmed and RestartRequired preserve it.
    assert!(should_remove_legacy_gamepad(
        false,
        false,
        SettleOutcome::Ready
    ));
    assert!(!should_remove_legacy_gamepad(
        false,
        false,
        SettleOutcome::Unconfirmed
    ));
    assert!(!should_remove_legacy_gamepad(
        false,
        false,
        SettleOutcome::RestartRequired
    ));
    assert!(!should_remove_legacy_gamepad(
        true,
        false,
        SettleOutcome::Ready
    ));
    assert!(!should_remove_legacy_gamepad(
        false,
        true,
        SettleOutcome::Ready
    ));
}
