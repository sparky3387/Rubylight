//! Removing Rubylight. Settings and drivers (Rubylight's own display and
//! gamepad drivers included) stay unless `--factory-reset` /
//! `--remove-drivers` asks otherwise.
mod files;

use files::{
    profile_note, remove_leftover_folders, remove_package_with, remove_profile, untrusted_siblings,
};
pub(crate) use files::{remove_earlier_folder, remove_layers, remove_stale_layers};

use crate::{
    detect::{self, UNINSTALL},
    install::{
        FIREWALL_RULE, LEGACY_FIREWALL_RULE, OWN_PROCESSES, legacy_start_menu_link, profile,
        start_menu_link,
    },
    log::line,
    payload, system,
    ui::Progress,
};
use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

pub struct Options {
    pub factory_reset: bool,
    pub remove_drivers: bool,
}
/// A removal that went through.
pub struct Removed {
    /// Problems the user must see.
    pub notes: Vec<String>,
    /// Windows must restart to finish removing the drivers (a driver
    /// script exited 3010 or reported `RESTART_REQUIRED`).
    pub restart: bool,
}
/// The installation to remove: the one the service runs from first (as
/// [`detect::Found::current`] resolves it), else the registered one, else
/// the folder this program runs from when it holds a Rubylight package.
/// Never a guess: run from Downloads on a PC without Rubylight, this is None.
pub fn install_location() -> Option<PathBuf> {
    let found = detect::scan();
    found
        .service_install
        .or_else(|| found.butterpollo.as_ref().and_then(|p| p.location.clone()))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf))
                .filter(|folder| is_package(folder) && payload::verify(folder).is_ok())
        })
}

/// Whether `folder` holds an installed Rubylight package.
fn is_package(folder: &Path) -> bool {
    payload::manifest(folder).is_ok_and(|entries| {
        entries
            .iter()
            .any(|entry| entry.path.eq_ignore_ascii_case("butterpollo.exe"))
    })
}
/// Why --remove-drivers leaves these drivers in a side-by-side installation.
const SHARED_DRIVERS_KEPT: &str = "The earlier virtual gamepad driver and libvirtualdisplay stay installed, as another host on this PC may use them. Rubylight's own display and virtual gamepad drivers were removed.";
/// Whether to stop and whether to delete the service named Rubylight's, whose
/// program this is: another host may hold the name, and then it is left alone.
/// Ours is deleted wherever it runs from: resolved through the Apps entry
/// alone, a service left registered to another folder would survive as a
/// zombie pointing at a deleted folder and block the next installation.
fn service_steps(program: Option<&Path>, _install: &Path) -> (bool, bool) {
    let ours = program.is_some_and(detect::our_service);
    (ours, ours)
}
/// Whether `path` is in `folder`, as Windows compares names: the service and
/// the Apps entry may spell the same folder in different case, and a service
/// that is ours but left registered keeps the next installation from starting.
fn inside(path: &Path, folder: &Path) -> bool {
    let name = |part: std::path::Component| part.as_os_str().to_string_lossy().to_lowercase();
    let mut path = path.components();
    folder
        .components()
        .all(|part| path.next().is_some_and(|own| name(own) == name(part)))
}
fn inside_canonical(path: &Path, folder: &Path) -> bool {
    if let (Ok(path), Ok(folder)) = (path.canonicalize(), folder.canonicalize()) {
        return inside(&path, &folder);
    }
    inside(path, folder)
}
/// Remove Rubylight; the notes are problems the user must see, though the
/// removal itself went through.
pub fn uninstall(options: &Options, progress: &Progress) -> Result<Removed> {
    let Some(install) = install_location() else {
        bail!("Rubylight is not installed on this PC");
    };
    line(format!("uninstalling from {}", install.display()));
    progress.set("Stopping Rubylight…");
    let side_by_side = detect::side_by_side();
    let service = detect::service();
    let (stop, delete) = service_steps(system::service_program(service).as_deref(), &install);
    if stop {
        // A service that would not stop must not be deleted under or task-killed around:
        // SCM failure actions would restart it over the removal. Bail out with everything
        // still installed instead of leaving a marked-for-delete zombie service.
        system::stop_service(service)
            .with_context(|| format!("stopping the {service} service before uninstall"))?;
    }
    system::kill(&OWN_PROCESSES);
    if delete {
        system::delete_service(service)?;
    }
    system::firewall_remove(FIREWALL_RULE);
    system::firewall_remove(LEGACY_FIREWALL_RULE);
    crate::install::untrust_console();
    remove_layers(&install);
    remove_earlier_folder(&install);
    let mut notes = Vec::new();

    let powershell = format!(
        "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())
    );
    let mut restart_needed = false;
    // Verify folder ownership, ACLs, and absence of reparse points before running
    // any driver uninstall script from `install` as NT AUTHORITY\SYSTEM.
    let drivers_trusted = if options.remove_drivers {
        match system::trusted_parents(&install)
            .and_then(|()| system::trusted_tree(&install, &[]))
            .and_then(|()| crate::install::verify_drivers_tree(&install))
        {
            Ok(()) => true,
            Err(error) => {
                line(format!(
                    "warning: skipping driver uninstall scripts in untrusted folder {}: {error:#}",
                    install.display()
                ));
                notes.push(format!(
                    "Driver uninstall scripts in {} were not run because the folder is not trusted ({error:#}). Remove any virtual drivers manually if needed.",
                    install.display()
                ));
                false
            }
        }
    } else {
        false
    };
    // A normal uninstall keeps every driver, Rubylight's own included (as
    // the dialog and the docs promise); `--remove-drivers` removes them.
    // Their certificates are trusted by the driver scripts' own uninstall.
    if !options.remove_drivers {
        line(
            "note: the virtual display and gamepad drivers stay installed; run uninstall with --remove-drivers to remove them",
        );
    }
    if options.remove_drivers && drivers_trusted {
        for (script_rel, progress_label, name, device_id) in [
            (
                crate::install::RUBYLIGHT_DISPLAY_SCRIPT,
                "Removing the Rubylight display driver…",
                "Rubylight display",
                "Root\\RubylightVDisplay",
            ),
            (
                crate::install::RUBYLIGHT_GAMEPAD_SCRIPT,
                "Removing the Rubylight virtual gamepad driver…",
                "Rubylight virtual gamepad",
                "Root\\RubylightVirtualGamepad",
            ),
        ] {
            let script = install.join(script_rel);
            if script.is_file() {
                progress.set(progress_label);
                let path = script.display().to_string();
                let arguments = [
                    "-NoLogo",
                    "-NonInteractive",
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    path.as_str(),
                    "-Uninstall",
                    "-InstallerBestEffort",
                ];
                let result = system::run_as_system(
                    &install,
                    &powershell,
                    &arguments,
                    Duration::from_secs(600),
                );
                let fallback =
                    format!("Its device ({device_id}) or driver package may still be installed");
                let (note, restart) = removal_outcome(name, &fallback, result);
                restart_needed |= restart;
                notes.extend(note);
            }
        }
    }
    if options.remove_drivers && side_by_side {
        line(format!("note: {SHARED_DRIVERS_KEPT}"));
    } else if options.remove_drivers {
        progress.set("Removing the virtual drivers…");
        if drivers_trusted {
            for (script, name, args) in [
                (
                    "drivers\\gamepad\\cleanup.ps1",
                    "virtual gamepad",
                    vec!["-InstallerBestEffort", "-RemoveDriverStorePackage:1"],
                ),
                // Left by an installation from before Rubylight's own driver.
                (
                    "drivers\\display\\install.ps1",
                    "earlier virtual display",
                    vec!["-Uninstall"],
                ),
            ] {
                let path = install.join(script);
                if path.is_file() {
                    let path = path.display().to_string();
                    let mut arguments = vec![
                        "-NoLogo",
                        "-NonInteractive",
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                        path.as_str(),
                    ];
                    arguments.extend(args);
                    let result = system::run_as_system(
                        &install,
                        &powershell,
                        &arguments,
                        Duration::from_secs(600),
                    );
                    let (note, restart) =
                        removal_outcome(name, "It may still be installed", result);
                    restart_needed |= restart;
                    notes.extend(note);
                }
            }
        }
        // The libvirtualdisplay and earlier virtual gamepad drivers; with
        // nothing left these change nothing.
        let removal = crate::libvirtualdisplay::remove(&mut crate::libvirtualdisplay::Native);
        restart_needed |= removal.restart;
        if let Some(error) = removal.error {
            notes.extend(removal_note(
                crate::install::LIBVIRTUALDISPLAY,
                "It may still be installed",
                Err(error),
            ));
        }
        let removal = crate::libvirtualgamepad::remove(&mut crate::libvirtualdisplay::Native);
        restart_needed |= removal.restart;
        if let Some(error) = removal.error {
            notes.extend(removal_note(
                crate::install::LIBVIRTUALGAMEPAD,
                "It may still be installed",
                Err(error),
            ));
        }
    }

    progress.set("Removing files…");
    let _ = std::fs::remove_file(start_menu_link());
    let _ = std::fs::remove_file(legacy_start_menu_link());
    // Earlier installers' entry, with Apollo's icon (install sweeps it too).
    let _ = std::fs::remove_file(
        system::program_data()
            .join("Microsoft\\Windows\\Start Menu\\Programs\\Butterpollo Rust.lnk"),
    );
    // Earlier setups staged in the settings folder; install sweeps it, and
    // an uninstall that keeps the profile must not leave it behind either.
    if let Err(error) = crate::install::remove_legacy_staging(&system::program_data()) {
        notes.push(format!("{error:#}. Delete that folder."));
    }
    system::delete_key(HKEY_LOCAL_MACHINE, &format!("{UNINSTALL}\\Butterpollo"));
    detect::forget_service();
    let install_safe = match system::trusted_parents(&install)
        .and_then(|()| system::trusted_tree(&install, &[]))
    {
        Ok(()) => true,
        Err(error) => {
            line(format!(
                "warning: leaving files in untrusted folder {} untouched: {error:#}",
                install.display()
            ));
            notes.push(format!(
                "Files in {} were left untouched because the folder or a parent is not trusted ({error:#}). Delete it manually after inspecting it.",
                install.display()
            ));
            false
        }
    };
    let self_exe = install_safe
        .then(|| {
            std::env::current_exe()
                .ok()
                .filter(|exe| inside_canonical(exe, &install))
        })
        .flatten();
    if install_safe {
        let touched = remove_package_with(
            &install,
            self_exe.as_deref(),
            &mut system::remove_file_later,
        );
        remove_leftover_folders(&install, &touched);
    }
    if options.factory_reset {
        progress.set("Deleting settings and paired devices…");
        let root = profile().parent().unwrap_or(&profile()).to_path_buf();
        let mut left = remove_profile(&root, &[]);
        // Copies setup moved aside as untrusted are settings folders too:
        // beside the root, under its `.untrusted-*` name, and no less
        // deleted by a reset that promises the whole data folder goes.
        for sibling in untrusted_siblings(&root) {
            line(format!(
                "factory reset: deleting the moved-aside settings folder {}",
                sibling.display()
            ));
            left.extend(remove_profile(&sibling, &[]));
        }
        if let Some(note) = profile_note(&root, &left) {
            line(format!("warning: {note}"));
            notes.push(note);
        }
    }
    // This program may run from the folder being removed: delete it once it
    // has exited, then the folder if nothing else is left in it (rd without
    // /s refuses a folder that is not empty). Skip queuing it for reboot
    // deletion above so an immediate reinstall does not lose its uninstall.exe.
    if let Some(exe) = self_exe {
        let cmd_exe = system::system32("cmd.exe");
        let ping_exe = system::system32("ping.exe");
        let work_dir = Path::new(&cmd_exe)
            .parent()
            .unwrap_or_else(|| Path::new(r"C:\Windows\System32"));
        let command = "\"%RL_PING%\" 127.0.0.1 -n 3 > nul & del /f /q \"%RL_UNINSTALL_EXE%\" & rd \"%RL_UNINSTALL_DIR%\"";
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new(&cmd_exe)
            .current_dir(work_dir)
            .env("RL_PING", &ping_exe)
            .env("RL_UNINSTALL_EXE", &exe)
            .env("RL_UNINSTALL_DIR", &install)
            .raw_arg(system::cmd_line(command))
            .creation_flags(0x0800_0000 | 0x0000_0008)
            .spawn();
    } else if install_safe {
        let _ = std::fs::remove_dir(&install);
    }
    if restart_needed {
        notes.push("Windows must restart to finish removing the drivers.".to_owned());
    }
    Ok(Removed {
        notes,
        restart: restart_needed,
    })
}

/// The note for a driver removal that failed: it exited with an error,
/// reported a `DRIVER_WARNING`, or did not run. `left` says what may remain.
fn removal_note(name: &str, left: &str, result: Result<(i32, String)>) -> Option<String> {
    removal_outcome(name, left, result).0
}
/// A driver removal's outcome: its failure note and whether Windows must
/// restart to finish it. The scripts signal that with exit code 3010 or a
/// `RESTART_REQUIRED` line while otherwise succeeding, which setup's exit
/// code must carry (3010), not a failure note.
fn removal_outcome(
    name: &str,
    left: &str,
    result: Result<(i32, String)>,
) -> (Option<String>, bool) {
    let (reason, restart) = match result {
        Ok((code, output)) => {
            let restart = code == 3010
                || output.contains("RESTART_REQUIRED")
                || output.contains("A reboot is required");
            if matches!(code, 0 | 3010) && !output.contains("DRIVER_WARNING") {
                return (None, restart);
            }
            line(format!("warning: removing the {name} driver: {output}"));
            let after = |marker: &str| {
                output
                    .lines()
                    .find_map(|line| line.split_once(marker))
                    .map(|(_, reason)| reason.trim().to_owned())
                    .filter(|reason| !reason.is_empty())
            };
            (
                after("driver action failed: ")
                    .or_else(|| after("DRIVER_WARNING: "))
                    .unwrap_or_else(|| format!("its script exited with code {code}")),
                restart,
            )
        }
        Err(error) => {
            line(format!("warning: removing the {name} driver: {error:#}"));
            (format!("{error:#}"), false)
        }
    };
    (
        Some(format!(
            "The {name} driver could not be removed: {}. {left}: remove it in Device Manager; the setup log has the details.",
            reason.trim_end_matches('.')
        )),
        restart,
    )
}

#[cfg(test)]
use files::*;

#[cfg(test)]
mod tests;
