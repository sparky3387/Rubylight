//! Tests for uninstall service handling, factory reset and driver notes.
mod files;

use super::*;
#[test]
fn only_rubylights_own_service_is_stopped_or_deleted() {
    let install = Path::new(r"C:\Program Files\Rubylight");
    let ours = install.join("butterpollo-service.exe");
    assert_eq!(service_steps(Some(&ours), install), (true, true));
    // The same folder as the service or the Apps entry spells it.
    let spelled = Path::new(r"c:\PROGRAM FILES\rubylight\butterpollo-service.exe");
    assert_eq!(service_steps(Some(spelled), install), (true, true));
    assert_eq!(
        service_steps(Some(&ours), Path::new(r"C:\Program Files\Rubylight\")),
        (true, true)
    );
    let beside = Path::new(r"C:\Program Files\Rubylight 2\butterpollo-service.exe");
    assert_eq!(service_steps(Some(beside), install), (true, true));
    // Rubylight's program in another folder than the Apps entry's is
    // stopped and deleted all the same: leaving it registered would keep
    // a zombie service pointing at the removed folder.
    let elsewhere = Path::new(r"D:\Other\butterpollo-service.exe");
    assert_eq!(service_steps(Some(elsewhere), install), (true, true));
    // Another host's ApolloService is neither, wherever it is.
    let theirs = Path::new(r"C:\Program Files\Vibepollo\tools\sunshinesvc.exe");
    assert_eq!(service_steps(Some(theirs), install), (false, false));
    let inside = install.join("tools").join("sunshinesvc.exe");
    assert_eq!(service_steps(Some(&inside), install), (false, false));
    assert_eq!(service_steps(None, install), (false, false));
}
#[test]
fn side_by_side_removing_drivers_keeps_what_another_host_may_use() {
    assert!(SHARED_DRIVERS_KEPT.contains("gamepad"));
    assert!(SHARED_DRIVERS_KEPT.contains("libvirtualdisplay"));
    // A Windows checkout may have CRLF line ends.
    let code = include_str!("../uninstall.rs").replace("\r\n", "\n");
    assert!(code.contains(
        "if options.remove_drivers && side_by_side {\n        line(format!(\"note: {SHARED_DRIVERS_KEPT}\"));"
    ));
    assert!(code.contains(
        "} else if options.remove_drivers {\n        progress.set(\"Removing the virtual drivers…\");"
    ));
    // Rubylight's own drivers go only when removal was asked for (and the
    // install folder passed trust verification), as the dialog and the docs
    // promise ("drivers stay" by default).
    assert!(code.contains(
        "if options.remove_drivers && drivers_trusted {\n        for (script_rel, progress_label, name, device_id) in ["
    ));
    assert!(code.contains("the virtual display and gamepad drivers stay installed; run uninstall with --remove-drivers"));
    // The record goes with the rest of the registration, or a later
    // normal installation would look side by side.
    assert!(code.contains("detect::forget_service();"));
}
fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}
#[test]
fn a_factory_reset_removes_the_profile_or_reports_leftovers() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("config");
    let key = profile.join("credentials").join("cakey.pem");
    write(&key, "x");
    write(&profile.join("sunshine.conf"), "x");
    // An indexer or antivirus holds the key open.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&key)
        .unwrap();
    let left = remove_profile(root.path(), &[]);
    assert_eq!(left, std::slice::from_ref(&key));
    assert!(!profile.join("sunshine.conf").exists());
    let note = profile_note(root.path(), &left).unwrap();
    assert!(note.contains("credentials, paired devices"), "{note}");
    assert!(note.contains(&key.display().to_string()), "{note}");
    assert!(note.contains(&root.path().display().to_string()), "{note}");
    drop(held);
    assert!(remove_profile(root.path(), &[]).is_empty());
    assert!(!root.path().exists());
    assert_eq!(profile_note(root.path(), &[]), None);
    // Long lists are cut short.
    let many: Vec<PathBuf> = (0..7).map(|n| root.path().join(n.to_string())).collect();
    let note = profile_note(root.path(), &many).unwrap();
    assert!(note.contains("2 more"), "{note}");
    assert!(!note.contains(&many[5].display().to_string()), "{note}");
}
#[test]
fn failed_driver_removals_become_notes() {
    let warning = "WARNING: [RubylightVirtualDisplay] DRIVER_WARNING: Rubylight display driver setup did not complete.\nWARNING: [RubylightVirtualDisplay] Installer best-effort driver action failed: pnputil /delete-driver oem9.inf /uninstall /force failed with exit code 5\n";
    let left = "Its device (Root\\RubylightVDisplay) or driver package may still be installed";
    assert_eq!(
        removal_note("Rubylight display", left, Ok((0, warning.into()))).unwrap(),
        "The Rubylight display driver could not be removed: pnputil /delete-driver oem9.inf /uninstall /force failed with exit code 5. Its device (Root\\RubylightVDisplay) or driver package may still be installed: remove it in Device Manager; the setup log has the details."
    );
    let note = removal_note(
        "virtual gamepad",
        "It may still be installed",
        Ok((1, String::new())),
    )
    .unwrap();
    assert!(note.contains("exited with code 1"), "{note}");
    // The native libvirtualdisplay removal's error.
    let note = removal_note(
        crate::install::LIBVIRTUALDISPLAY,
        "It may still be installed",
        Err(anyhow::anyhow!(
            "pnputil /remove-device ROOT\\DISPLAY\\0001 failed with exit code 5"
        )),
    )
    .unwrap();
    assert_eq!(
        note,
        "The old libvirtualdisplay driver could not be removed: pnputil /remove-device ROOT\\DISPLAY\\0001 failed with exit code 5. It may still be installed: remove it in Device Manager; the setup log has the details."
    );
    assert_eq!(
        removal_note(
            "virtual gamepad",
            "It may still be installed",
            Ok((0, "done\n".into()))
        ),
        None
    );
    // Removed but Windows must restart: no failure note, and the restart
    // is reported so setup exits 3010 instead of 0.
    assert_eq!(
        removal_outcome(
            "Rubylight display",
            "It may still be installed",
            Ok((3010, "RESTART_REQUIRED\n".into())),
        ),
        (None, true)
    );
    assert_eq!(
        removal_outcome(
            "Rubylight display",
            "It may still be installed",
            Ok((0, "RESTART_REQUIRED\n".into())),
        ),
        (None, true)
    );
    assert_eq!(
        removal_outcome(
            "Rubylight display",
            "It may still be installed",
            Ok((0, "done\n".into())),
        ),
        (None, false)
    );
}
