#![windows_subsystem = "windows"]
//! Rubylight setup. Installs or updates Rubylight, replacing an installed
//! Vibepollo, Rubylight C++, Apollo or Sunshine in place (settings, paired
//! devices, apps and drivers are kept) or keeping them and installing alongside
//! them with its own service, ports and settings, and removes Rubylight again.
//!
//! rubylight-setup.exe [--quiet] [--install-dir <folder>] [--no-gamepad-driver]
//!                       [--no-display-driver] [--usbip-driver | --no-usbip-driver]
//!                       [--wake-on-lan | --no-wake-on-lan] [--no-start] [--end-streams]
//!                       [--side-by-side]
//! rubylight-setup.exe --uninstall [--quiet] [--factory-reset] [--remove-drivers]
//! rubylight-setup.exe --repair-drivers [--driver display|gamepad]... [--now]
//!                       (the service runs it without --now)
//! rubylight-setup.exe --repair [--quiet]
#![warn(clippy::undocumented_unsafe_blocks)]

// Shared with butterpollo-session, which uses more of this module.
#[allow(dead_code, reason = "shared module via #[path]; setup uses a subset")]
#[path = "../../core/session/src/acl.rs"]
mod acl;
mod detect;
// Shared with butterpollo-media-policy, which uses more of this module.
#[allow(dead_code, reason = "shared module via #[path]; setup uses a subset")]
#[path = "../../core/media-policy/src/encoder_gpu.rs"]
mod encoder_gpu;
mod finish_qr;
mod gpu;
#[path = "../../core/session/src/host_service.rs"]
mod host_service;
mod install;
mod libvirtualdisplay;
mod libvirtualgamepad;
mod log;
// Shared with the host's butterpollo-win-io, which uses more of them.
#[allow(dead_code, reason = "shared module via #[path]; setup uses a subset")]
#[path = "../../windows/io/src/net_adapter.rs"]
mod net_adapter;
mod payload;
#[cfg(test)]
mod profile_tests;
mod repair;
mod system;
mod ui;
mod ui_theme;
mod uninstall;
mod update;
#[path = "../../core/src/update_files.rs"]
mod update_files;
mod usbip;
#[path = "../../core/session/src/version.rs"]
mod version;
mod wake;
// Shared with the host's butterpollo-win-io, which uses more of this module.
#[allow(dead_code, reason = "shared module via #[path]; setup uses a subset")]
#[path = "../../windows/io/src/wmi.rs"]
mod wmi;

use std::path::PathBuf;

const TITLE: &str = "Rubylight setup";

#[derive(Default)]
struct Arguments {
    quiet: bool,
    update: bool,
    uninstall: bool,
    help: bool,
    install_dir: Option<PathBuf>,
    no_gamepad_driver: bool,
    no_display_driver: bool,
    usbip_driver: Option<bool>,
    wake_on_lan: Option<bool>,
    no_start: bool,
    /// Install even while the host streams, ending the stream. Without it a
    /// quiet setup refuses; the setup window asks instead.
    end_streams: bool,
    /// Keep other hosts and install alongside them.
    side_by_side: bool,
    factory_reset: bool,
    remove_drivers: bool,
    /// The service found a driver missing: set it up again.
    repair_drivers: bool,
    /// With --repair-drivers: the drivers to set up again; both by default.
    drivers: Vec<install::Driver>,
    /// With --repair-drivers: a person asks. The repair shows its progress and
    /// result and ignores the once-a-day limit and the --no-display-driver
    /// choice, which bind the service's plain `--repair-drivers`.
    now: bool,
    /// Repair the installation once: the service, both drivers, the firewall
    /// rule and the Start menu shortcut (crate::repair).
    repair: bool,
    /// Diagnostics: write what setup found to this file and exit.
    detect: Option<PathBuf>,
    /// Diagnostics: unpack and verify the package into this folder and exit.
    extract: Option<PathBuf>,
}
fn arguments() -> Result<Arguments, String> {
    parse_arguments(std::env::args().skip(1))
}
fn parse_arguments(mut args: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    while let Some(arg) = args.next() {
        match arg.to_ascii_lowercase().as_str() {
            "--quiet" | "/quiet" | "/s" | "/qn" => parsed.quiet = true,
            "--uninstall" | "/uninstall" => parsed.uninstall = true,
            "--update" => parsed.update = true,
            "--help" | "-h" | "/?" => parsed.help = true,
            "--install-dir" => {
                parsed.install_dir = Some(PathBuf::from(
                    args.next().ok_or("--install-dir needs a folder")?,
                ))
            }
            "--no-gamepad-driver" => parsed.no_gamepad_driver = true,
            "--no-display-driver" => parsed.no_display_driver = true,
            "--usbip-driver" | "--no-usbip-driver" => {
                if parsed.usbip_driver.is_some() {
                    return Err("choose only one USB/IP driver option".into());
                }
                parsed.usbip_driver = Some(arg.eq_ignore_ascii_case("--usbip-driver"));
            }
            "--wake-on-lan" | "--no-wake-on-lan" => {
                if parsed.wake_on_lan.is_some() {
                    return Err("choose only one Wake-on-LAN option".into());
                }
                parsed.wake_on_lan = Some(arg.eq_ignore_ascii_case("--wake-on-lan"));
            }
            "--no-start" => parsed.no_start = true,
            "--end-streams" => parsed.end_streams = true,
            "--side-by-side" => parsed.side_by_side = true,
            "--factory-reset" => parsed.factory_reset = true,
            "--remove-drivers" => parsed.remove_drivers = true,
            "--repair-drivers" => parsed.repair_drivers = true,
            "--now" => parsed.now = true,
            "--driver" => {
                let name = args.next().ok_or("--driver needs display or gamepad")?;
                let driver = install::Driver::parse(&name)
                    .ok_or_else(|| format!("unknown driver {name}: use display or gamepad"))?;
                if !parsed.drivers.contains(&driver) {
                    parsed.drivers.push(driver);
                }
            }
            "--repair" => parsed.repair = true,
            "--detect" => {
                parsed.detect = Some(PathBuf::from(args.next().ok_or("--detect needs a file")?))
            }
            "--extract" => {
                parsed.extract = Some(PathBuf::from(
                    args.next().ok_or("--extract needs a folder")?,
                ))
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    if parsed.side_by_side
        && (parsed.uninstall || parsed.update || parsed.repair_drivers || parsed.repair)
    {
        return Err("--side-by-side only applies when installing; every other run follows how Rubylight was installed".into());
    }
    if parsed.repair && (parsed.uninstall || parsed.update || parsed.repair_drivers) {
        return Err("--repair runs on its own".into());
    }
    if !parsed.drivers.is_empty() && !parsed.repair_drivers {
        return Err("--driver only applies with --repair-drivers".into());
    }
    if parsed.repair_drivers && parsed.drivers.is_empty() {
        parsed.drivers = install::Driver::ALL.to_vec();
    }
    Ok(parsed)
}
const USAGE: &str = "rubylight-setup.exe [--quiet] [--install-dir <folder>] [--no-gamepad-driver] [--no-display-driver] [--usbip-driver | --no-usbip-driver] [--wake-on-lan | --no-wake-on-lan] [--no-start] [--end-streams] [--side-by-side]\n\
rubylight-setup.exe --uninstall [--quiet] [--factory-reset] [--remove-drivers]\n\
rubylight-setup.exe --repair-drivers [--driver display|gamepad]... [--now]\n\
rubylight-setup.exe --repair [--quiet]\n\n\
--repair-drivers sets the virtual display and gamepad drivers up again from this installation, or only those --driver names. The Rubylight service runs it by itself for a driver that went missing, at most once a day per driver and version, never during a stream and never for a driver left out with --no-display-driver or --no-gamepad-driver. --now is for a person: it shows progress and the result and ignores those limits, though it still refuses while a stream runs.\n\n\
--repair repairs the installed Rubylight once: it starts the service again when it is stopped or does not answer (or puts the service back when only the Apps entry and package remain), sets both drivers up again (without the daily limit, but never one left out at install) and puts back the Windows Firewall rule, the Start menu shortcut, the console certificate trust and the Apps entry.\n\n\
A quiet setup refuses to install while Rubylight is streaming; --end-streams ends the stream instead, and the client can reconnect once setup has finished.\n\n\
--usbip-driver installs the bundled Steam Deck and DualSense USB audio and haptics driver. It is optional, off by default, and its choice is kept for updates. --no-usbip-driver skips it without removing a shared driver.\n\n\
--wake-on-lan turns on the wake settings of the wired network adapters, so a client can wake this PC from sleep. It is optional, off by default, and its choice is kept for updates. --no-wake-on-lan leaves the adapters as they are.\n\n\
By default setup uninstalls Vibepollo, Apollo and Sunshine and imports their settings. --side-by-side keeps them instead: Rubylight installs alongside with its own service (RubylightService), its own ports and new settings, and clients add this PC with the port setup reports. Updates, repairs and uninstalling keep to that. Without another host on this PC it installs the same way, so another host can follow. An installed Rubylight that runs as ApolloService is refused: uninstall it first. Setup does not turn a side-by-side installation into a replacing one; uninstall it and delete its settings first.\n\n\
Rubylight needs an AMD Radeon GPU with its AMF video encoder, an NVIDIA GPU with its NVENC video encoder or an Intel GPU with its Quick Sync video encoder; setup explains and stops on any other PC.\n\n\
Exit codes: 0 done, 3010 done but Windows must restart, 1223 cancelled, 1 failed.";

fn main() {
    // Restrict implicit/transitive DLL loads to System32 before any COM/UI/WMI call
    // so a DLL planted beside setup.exe in Downloads is never loaded elevated.
    {
        use windows::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
        };
        // SAFETY: `LOAD_LIBRARY_SEARCH_SYSTEM32` is a valid flag constant.
        let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    }
    // Before any window, so every dialog renders sharp on every monitor.
    ui_theme::per_monitor_dpi();
    ui_theme::allow_dark_mode();
    let args = match arguments() {
        Ok(args) => args,
        Err(error) => {
            ui::message_box(TITLE, &format!("{error}\n\n{USAGE}"));
            std::process::exit(87);
        }
    };
    if args.help {
        ui::message_box(TITLE, USAGE);
        return;
    }
    if let Some(file) = &args.detect {
        let found = detect::scan();
        let folder = detect::install_dir(&found, args.install_dir.clone());
        let report = format!(
            "install folder: {}\nprevious installation: {:?}\n\n{}\n\n{found:#?}\n",
            folder.display(),
            found.previous_root(),
            detect::summary(
                &found,
                &folder,
                found.installed_side_by_side() || args.side_by_side,
                install::updates_in_place(&found, &folder),
            )
        );
        std::process::exit(i32::from(std::fs::write(file, report).is_err()));
    }
    if let Some(folder) = &args.extract {
        let result = (|| -> anyhow::Result<usize> {
            let mut payload = payload::Payload::open()?
                .ok_or_else(|| anyhow::anyhow!("this setup.exe carries no package"))?;
            payload.extract(folder)?;
            Ok(payload::verify(folder)?.len())
        })();
        std::process::exit(match result {
            Ok(_) => 0,
            Err(error) => {
                ui::message_box(TITLE, &format!("{error:#}"));
                1
            }
        });
    }
    // The setup log lives in %TEMP%: open it before anything can refuse,
    // so even a refusal before elevation is logged and can name the log.
    // Skip when `--repair-drivers` runs as SYSTEM so we never drop an orphan
    // log in `C:\Windows\Temp` before redirecting to `profile\logs\driver-repair.log`.
    if !(args.repair_drivers && system::is_local_system()) {
        log::open();
    }
    // Read-only refusals first, before the UAC prompt: Rubylight streams
    // only through AMD AMF, NVIDIA NVENC or Intel Quick Sync, and an install or update needs
    // this setup.exe to carry its package. Neither needs administrator
    // rights to decide, so a PC that cannot run Rubylight (or a package-less
    // setup) is refused without ever asking to elevate.
    let installs = !args.uninstall && !args.repair_drivers && !args.repair;
    let refusal = installs.then(gpu::refusal).flatten();
    let payload_problem = installs
        .then(|| match payload::Payload::open() {
            Ok(Some(_)) => None,
            Ok(None) => Some(anyhow::anyhow!(
                "this setup.exe carries no package; build it with build.ps1 -Package"
            )),
            Err(error) => Some(error),
        })
        .flatten();
    let preflight = if let Some(refusal) = refusal {
        Some(("This PC cannot run Rubylight", anyhow::Error::new(refusal)))
    } else {
        payload_problem.map(|error| {
            (
                if args.update {
                    "Rubylight could not be updated"
                } else {
                    "Rubylight could not be installed"
                },
                error,
            )
        })
    };
    if let Some((heading, error)) = &preflight {
        if args.update {
            // The console shows the update record, so it says why there.
            update::record_refusal(&install::profile(), None, error);
        }
        std::process::exit(failed(args.quiet, heading, error));
    }
    if !system::elevated() {
        let code = match system::relaunch_elevated() {
            // Declining the UAC prompt is a cancellation, not a failure:
            // exit 1223 silently, with no error dialog behind it.
            Ok(1223) => {
                log::line("cancelled at the administrator prompt");
                1223
            }
            Ok(code) => code,
            Err(error) => {
                if !args.quiet {
                    ui::message_box(
                        TITLE,
                        &format!("Could not start Rubylight Setup as administrator: {error:#}"),
                    );
                }
                1
            }
        };
        std::process::exit(code);
    }
    if args.repair_drivers {
        // Run as SYSTEM, whose %TEMP% nobody looks in: log with the host once
        // the profile folder is verified as Rubylight's (never follow an
        // untrusted junction as SYSTEM).
        let profile = install::profile();
        if install::prepare_profile(&profile, true).is_ok() {
            log::open_at(profile.join("logs").join("driver-repair.log"), true);
        } else {
            log::open();
        }
    }
    // One setup at a time, in every mode: a second setup (a fresh install
    // while an update runs, either while a repair runs) would stage,
    // switch and remove under the first. The service's unattended driver
    // repair is the one exception: it skips quietly and the service asks
    // again later, as it does on the driver lock.
    let _setup_lock = match system::try_setup_lock() {
        Ok(file) => Some(file),
        Err(error) if system::setup_lock_contended(&error) => {
            log::line("another Rubylight setup is running; not starting a second one");
            if args.repair_drivers && !args.now {
                std::process::exit(0);
            }
            std::process::exit(failed(
                args.quiet,
                "Another Rubylight setup is running",
                &anyhow::anyhow!(
                    "Another Rubylight setup is running on this PC. Close it, then run setup again. Nothing has been changed."
                ),
            ));
        }
        Err(error) => {
            // Not contention, but still no lock: fail closed like contention
            // instead of running unlocked. Two setups staging under each
            // other is exactly what this lock exists to prevent, and a lock
            // that cannot be taken (permissions, a wedged folder) must not
            // silently downgrade to none. The service's unattended repair is
            // the one quiet skip, as on contention.
            log::line(format!(
                "the setup-wide lock could not be taken ({error}); not running unlocked"
            ));
            if args.repair_drivers && !args.now {
                std::process::exit(0);
            }
            std::process::exit(failed(
                args.quiet,
                "The setup-wide lock could not be taken",
                &anyhow::anyhow!(
                    "Rubylight setup could not take its lock ({error}), so nothing has been changed. Check the Rubylight folder permissions, then run setup again."
                ),
            ));
        }
    };
    // Tasks and ephemeral folders of setups that died mid-run, now that no
    // other setup is live to own one (see system::sweep_stale_setup_tasks).
    system::sweep_stale_setup_tasks();
    let code = if args.repair_drivers {
        // The service runs it unattended and quiet; a person sees progress
        // and the result.
        let by_hand = args.now;
        let run = if by_hand {
            install::RepairRun::ByHand
        } else {
            install::RepairRun::Service
        };
        let drivers = args.drivers.clone();
        match ui::progress(TITLE, "Repairing the drivers", !by_hand, move |progress| {
            install::repair_drivers(&progress, run, &drivers)
        }) {
            Ok(repair) => {
                if by_hand {
                    let text = repair.text();
                    let heading = if repair.repaired.is_empty() && !repair.skipped.is_empty() {
                        "No driver was set up again"
                    } else {
                        "The drivers are repaired"
                    };
                    ui::finished(TITLE, heading, &text, true, None);
                }
                if repair.restart { 3010 } else { 0 }
            }
            Err(error) => failed(!by_hand, "The drivers could not be repaired", &error),
        }
    } else if args.update {
        match args.install_dir.as_ref() {
            Some(folder) if args.quiet && !args.uninstall => {
                let folder = folder.clone();
                let end_streams = args.end_streams;
                let usbip_driver = usbip::selected(&install::profile(), args.usbip_driver);
                let wake_on_lan = args.wake_on_lan;
                match ui::progress(TITLE, "Updating Rubylight", true, move |progress| {
                    let mut notes = Vec::new();
                    let mut restart_needed = false;
                    let folder = system::win32_path(&folder)?;
                    // A lost or malformed record heals here too, for the
                    // launcher and the scripts, as a reinstall's does.
                    detect::record_service(detect::side_by_side())?;
                    // As a reinstall does. In-app updates never set the
                    // drivers up, so hosts updated from the console since
                    // rc.22 had none.
                    update::run(&folder, true, end_streams, &progress, &mut || {
                        restart_needed |= install::install_drivers(
                            &folder,
                            !install::display_driver_declined(),
                            !install::gamepad_driver_declined(),
                            usbip_driver,
                            &progress,
                            &mut notes,
                        );
                    })?;
                    if let Err(error) = usbip::remember(&install::profile(), usbip_driver) {
                        notes.push(format!(
                            "The USB audio and haptics driver choice could not be saved: {error:#}"
                        ));
                    }
                    // Hosts updated from the console keep the names Windows
                    // shows from their first install; bring them up to date.
                    if let Err(error) = install::refresh_service_name() {
                        notes.push(format!("The service name could not be updated: {error:#}"));
                    }
                    if let Err(error) = install::secure_install(&folder) {
                        notes.push(format!(
                            "The permissions of {} could not be restricted: {error:#}",
                            folder.display()
                        ));
                    }
                    install::refresh_entries(&folder, &mut notes);
                    wake::after_update(&install::profile(), wake_on_lan, &mut notes, |notes| {
                        wake_on_lan_notes(&folder, notes)
                    });
                    for note in notes {
                        log::line(format!("note: {note}"));
                    }
                    anyhow::Ok(restart_needed)
                }) {
                    Ok(true) => 3010,
                    Ok(false) => 0,
                    Err(error) => failed(true, "Rubylight could not be updated", &error),
                }
            }
            _ => failed(
                true,
                "Invalid update arguments",
                &anyhow::anyhow!("--update requires --quiet and --install-dir"),
            ),
        }
    } else if args.repair {
        repair::run_repair(args.quiet)
    } else if args.uninstall {
        run_uninstall(&args)
    } else {
        run_install(&args)
    };
    log::line(format!("exit code {code}"));
    std::process::exit(code);
}

/// Initial `(display_driver, gamepad_driver)` choices for [`run_install`].
/// Upgrading an existing installation preserves drivers previously left out
/// unless changed interactively; explicit `--no-*-driver` flags always opt out.
fn initial_driver_choices(
    existing_install: bool,
    no_display_driver: bool,
    no_gamepad_driver: bool,
    display_declined: bool,
    gamepad_declined: bool,
) -> (bool, bool) {
    let display = !no_display_driver && (!existing_install || !display_declined);
    let gamepad = !no_gamepad_driver && (!existing_install || !gamepad_declined);
    (display, gamepad)
}

fn run_install(args: &Arguments) -> i32 {
    let found = detect::scan();
    let mut folder = detect::install_dir(&found, args.install_dir.clone());
    let existing = found.current().is_some();
    let (display_driver, mut gamepad_driver) = initial_driver_choices(
        existing,
        args.no_display_driver,
        args.no_gamepad_driver,
        existing && install::display_driver_declined(),
        existing && install::gamepad_driver_declined(),
    );
    let mut usbip_driver = usbip::selected(&install::profile(), args.usbip_driver);
    let mut wake_on_lan = wake::selected(&install::profile(), args.wake_on_lan);
    let mut end_streams = args.end_streams;
    let mut side_by_side = match found.side_by_side(args.side_by_side) {
        Ok(side_by_side) => side_by_side,
        Err(error) => return failed(args.quiet, "Rubylight could not be installed", &error),
    };
    // Sampled for the dialogs below and re-probed before installing (see
    // the re-probe after them); both stay false in a quiet run.
    let mut streaming = false;
    let mut previous_host = false;
    if !args.quiet {
        // A side-by-side installation is never converted without saying so.
        if found.installed_side_by_side() {
            let hosts = found.other_hosts();
            let names = detect::in_words(&hosts);
            let (heading, other) = if hosts.is_empty() {
                ("Rubylight runs side by side".to_owned(), None)
            } else {
                (
                    format!("Rubylight runs alongside {names}"),
                    Some(format!("Replace {names}…")),
                )
            };
            loop {
                let choice = ui::ask(
                    TITLE,
                    &heading,
                    "Setup updates Rubylight and keeps it side by side: other hosts and their drivers are not changed.",
                    "Update Rubylight",
                    other.as_deref(),
                    None,
                );
                if choice.other {
                    ui::message_box(TITLE, &detect::conversion_refusal(&hosts));
                    continue;
                }
                if !choice.accepted {
                    return 1223;
                }
                break;
            }
        } else if !args.side_by_side
            && found.current().is_none()
            && let Some(hosts) = detect::host_choice(&found)
        {
            let choice = ui::ask(
                TITLE,
                &hosts.heading,
                &hosts.text,
                &hosts.replace,
                Some(&hosts.keep),
                None,
            );
            if choice.other {
                side_by_side = true;
            } else if !choice.accepted {
                return 1223;
            }
        }
        // Updating from inside a stream is fine: the stream ends while
        // Rubylight restarts and the client connects again afterwards, as
        // with Vibepollo's installer. A new side-by-side installation has no
        // host of its own to ask; the default port's answer is the other's.
        streaming =
            (found.current().is_some() || !side_by_side) && install::streaming(&install::profile());
        // A previous host that setup stops is warned about even when it
        // cannot positively report a stream: Vibepollo, Apollo and
        // Sunshine blank the counts, and install ends their processes
        // all the same.
        previous_host = found.current().is_some()
            || (!side_by_side
                && (!found.other_hosts().is_empty() || !found.other_services.is_empty()));
        let choosable = args.install_dir.is_none() && detect::folder_choosable(&found);
        loop {
            let mut text = detect::summary(
                &found,
                &folder,
                side_by_side,
                install::updates_in_place(&found, &folder),
            );
            if streaming {
                text.push_str("\n\nRubylight is streaming. Installing ends the stream and closes games started from Moonlight; connect again when setup has finished.");
            } else if previous_host {
                text.push_str("\n\nA streaming host is already installed on this PC. Setup stops it, so any stream it is serving ends and games started from it close; connect again when setup has finished.");
            }
            let choice = ui::ask(
                TITLE,
                &format!("Install Rubylight {}", env!("CARGO_PKG_VERSION")),
                &text,
                if args.usbip_driver.is_none() || args.wake_on_lan.is_none() {
                    "Next"
                } else {
                    "Install Rubylight"
                },
                choosable.then_some("Change folder…"),
                (!args.no_gamepad_driver).then_some((
                    "Install the virtual gamepad driver for controllers",
                    gamepad_driver,
                )),
            );
            gamepad_driver = !args.no_gamepad_driver && choice.checked;
            if choice.other {
                if let Some(picked) = ui::pick_folder("Choose where to install Rubylight", &folder)
                {
                    if system::local_drive(&picked) {
                        folder = detect::chosen_folder(&picked);
                    } else {
                        ui::message_box(
                            TITLE,
                            "Choose a folder on a drive of this PC. The Rubylight service cannot run from a network or removable drive.",
                        );
                    }
                }
                continue;
            }
            if !choice.accepted {
                return 1223;
            }
            end_streams |= streaming || previous_host;
            break;
        }
        if args.usbip_driver.is_none() {
            let choice = ui::ask(
                TITLE,
                "Steam Deck and DualSense USB audio and haptics",
                "The bundled usbip-win2 driver enables native Steam Deck controllers and DualSense USB audio for waveform haptics. A compatible client is required.\n\nInstalling it can reconnect USB devices and require a Windows restart. Setup never restarts Windows automatically. Existing USB/IP installations are kept, and this shared driver remains installed when Rubylight is removed.",
                if args.wake_on_lan.is_none() {
                    "Next"
                } else {
                    "Install Rubylight"
                },
                None,
                Some(("Install USB audio and haptics support", usbip_driver)),
            );
            if !choice.accepted {
                return 1223;
            }
            usbip_driver = choice.checked;
        }
        if args.wake_on_lan.is_none() {
            let adapters = wake::adapters().unwrap_or_else(|error| {
                log::line(format!(
                    "note: the network adapters could not be listed: {error:#}"
                ));
                Vec::new()
            });
            let choice = ui::ask(
                TITLE,
                "Wake this PC from a client",
                &wake::question(&adapters),
                "Install Rubylight",
                None,
                Some(("Turn on Wake-on-LAN", wake_on_lan)),
            );
            if !choice.accepted {
                return 1223;
            }
            wake_on_lan = choice.checked;
        }
    }
    // The dialogs above took time, and the streaming answer was sampled
    // before the first of them: probe again immediately before the
    // progress phase, and say so once if a stream started in between
    // (a quiet setup keeps refusing in `install` instead).
    let streaming_now =
        (found.current().is_some() || !side_by_side) && install::streaming(&install::profile());
    if streaming_now && !streaming && !previous_host && !args.quiet {
        ui::message_box(
            TITLE,
            "Rubylight is streaming. Installing ends the stream and closes games started from Moonlight; connect again when setup has finished.",
        );
    }
    if !args.quiet {
        end_streams |= streaming_now;
    }
    let options = install::Options {
        install_dir: Some(folder),
        gamepad_driver,
        display_driver,
        usbip_driver,
        start: !args.no_start,
        end_streams,
        side_by_side,
    };
    let result = ui::progress(TITLE, "Installing Rubylight", args.quiet, move |progress| {
        install::install(&options, &progress)
    });
    match result {
        Ok(mut outcome) => {
            if wake_on_lan {
                wake_on_lan_notes(&outcome.install, &mut outcome.notes);
            }
            if let Err(error) = wake::remember(&install::profile(), wake_on_lan) {
                outcome.notes.push(format!("{error:#}"));
            }
            for note in &outcome.notes {
                log::line(format!("note: {note}"));
            }
            for warning in &outcome.warnings {
                log::line(format!("warning: {warning}"));
            }
            let side_by_side_text = outcome.side_by_side.then(|| {
                install::side_by_side_result(
                    outcome.web_port,
                    &install::pc_address(),
                    &found.other_hosts(),
                )
            });
            if let Some(text) = &side_by_side_text {
                log::line(format!(
                    "console: https://localhost:{}; {text}",
                    outcome.web_port
                ));
            }
            if !args.quiet {
                let mut text = format!(
                    "Pair a device and add apps at https://localhost:{}.\nInstalled in {}.",
                    outcome.web_port,
                    outcome.install.display()
                );
                if let Some(side_by_side_text) = &side_by_side_text {
                    text.push_str("\n\n");
                    text.push_str(side_by_side_text);
                }
                if outcome.restart_needed {
                    text.push_str("\n\nRestart Windows to finish installing the drivers.");
                }
                for note in &outcome.notes {
                    text.push_str("\n\n");
                    text.push_str(note);
                }
                for warning in &outcome.warnings {
                    text.push_str("\n\n");
                    text.push_str(warning);
                }
                // After the install committed: read-only, bounded, never an error.
                finish_qr::show_if_interactive(args.quiet, !args.no_start, outcome.web_port, &text);
            }
            if outcome.restart_needed { 3010 } else { 0 }
        }
        // install() has started again what it stopped.
        Err(error) => failed(args.quiet, "Rubylight could not be installed", &error),
    }
}
fn run_uninstall(args: &Arguments) -> i32 {
    let mut options = uninstall::Options {
        factory_reset: args.factory_reset,
        remove_drivers: args.remove_drivers,
    };
    if !args.quiet {
        let choice = ui::ask(
            TITLE,
            "Remove Rubylight?",
            if detect::side_by_side() {
                "Streaming stops and the Rubylight service is removed. Other hosts on this PC and the drivers they use are not changed."
            } else {
                "Streaming stops and the Rubylight service is removed. Drivers stay installed unless you run uninstall with --remove-drivers; shared USBip always stays installed and can be removed separately in Windows Settings."
            },
            "Remove Rubylight",
            None,
            Some((
                "Factory reset: delete all settings, paired devices, logs, clips, backups and co-op copies",
                args.factory_reset,
            )),
        );
        if !choice.accepted {
            return 1223;
        }
        options.factory_reset = choice.checked;
    }
    let result = ui::progress(TITLE, "Removing Rubylight", args.quiet, move |progress| {
        uninstall::uninstall(&options, &progress)
    });
    match result {
        Ok(removed) => {
            if !args.quiet {
                ui::finished(
                    TITLE,
                    "Rubylight was removed",
                    &removed.notes.join("\n\n"),
                    true,
                    None,
                );
            }
            if removed.restart { 3010 } else { 0 }
        }
        Err(error) => failed(args.quiet, "Rubylight could not be removed", &error),
    }
}
/// Apply the Wake-on-LAN settings after an install or update. A failure is a
/// note for the log and the finished dialog; the installation itself stands.
fn wake_on_lan_notes(install: &std::path::Path, notes: &mut Vec<String>) {
    match wake::apply(install) {
        Ok(changes) if changes.is_empty() => log::line("Wake-on-LAN: already set up"),
        Ok(changes) => log::line(format!("Wake-on-LAN is set up: {}.", changes.join("; "))),
        Err(error) => notes.push(format!(
            "Wake-on-LAN could not be set up: {error:#}. The Rubylight console can try again."
        )),
    }
}
fn failed(quiet: bool, heading: &str, error: &anyhow::Error) -> i32 {
    log::line(format!("error: {error:#}"));
    if !quiet {
        let log =
            log::path().map_or_else(String::new, |p| format!("\n\nSetup log: {}", p.display()));
        ui::finished(TITLE, heading, &format!("{error:#}{log}"), false, None);
    }
    1
}
/// Ask the desktop Explorer shell (`IShellDispatch2::ShellExecute`) to open `url` so the
/// user's browser launches de-elevated rather than inheriting setup's administrator token.
fn open_unelevated(url: &str) -> windows::core::Result<()> {
    use windows::{
        Win32::{
            System::{
                Com::{
                    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
                    CoInitializeEx, CoUninitialize, IDispatch, IServiceProvider,
                },
                Variant::VARIANT,
            },
            UI::{
                Shell::{
                    CSIDL_DESKTOP, IShellBrowser, IShellDispatch2, IShellFolderViewDual,
                    IShellView, IShellWindows, SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP,
                    SWFO_NEEDDISPATCH, ShellWindows,
                },
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
        core::{BSTR, Interface},
    };
    // SAFETY: COM is initialized on this thread before creating shell objects and uninitialized
    // after all COM references in the inner closure are dropped; out-pointers and VARIANTs live
    // for the full duration of each call.
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| -> windows::core::Result<()> {
            let windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
            let mut hwnd = 0i32;
            let desktop = VARIANT::from(CSIDL_DESKTOP as i32);
            let empty = VARIANT::default();
            let dispatch = windows.FindWindowSW(
                &desktop,
                &empty,
                SWC_DESKTOP,
                &mut hwnd,
                SWFO_NEEDDISPATCH,
            )?;
            let provider: IServiceProvider = dispatch.cast()?;
            let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser)?;
            let view: IShellView = browser.QueryActiveShellView()?;
            let view_dispatch: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
            let folder_view: IShellFolderViewDual = view_dispatch.cast()?;
            let app: IShellDispatch2 = folder_view.Application()?.cast()?;
            let verb = VARIANT::from(BSTR::from("open"));
            let show = VARIANT::from(SW_SHOWNORMAL.0);
            app.ShellExecute(&BSTR::from(url), &empty, &empty, &verb, &show)
        })();
        if initialized {
            CoUninitialize();
        }
        result
    }
}

fn open(url: &str) {
    if let Err(error) = open_unelevated(url) {
        log::line(format!(
            "note: opening console via Explorer shell failed ({error}); falling back to ShellExecuteW"
        ));
        let url = windows::core::HSTRING::from(url);
        // SAFETY: the verb and URL are NUL-terminated and outlive the call.
        unsafe {
            windows::Win32::UI::Shell::ShellExecuteW(
                None,
                windows::core::w!("open"),
                &url,
                None,
                None,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Arguments, String> {
        parse_arguments(args.iter().map(|arg| (*arg).to_owned()))
    }
    #[test]
    fn an_update_rewrites_the_service_record_before_it_runs() {
        let update = include_str!("main.rs")
            .split("} else if args.update {")
            .nth(1)
            .unwrap();
        let record = update
            .find("detect::record_service(detect::side_by_side())?;")
            .unwrap();
        assert!(record < update.find("update::run(&folder").unwrap());
    }
    #[test]
    fn side_by_side_is_an_install_option_that_help_explains() {
        assert!(!parse(&[]).unwrap().side_by_side);
        assert!(parse(&["--quiet", "--side-by-side"]).unwrap().side_by_side);
        assert!(parse(&["--SIDE-BY-SIDE"]).unwrap().side_by_side);
        for other in ["--uninstall", "--update", "--repair-drivers"] {
            let error = parse(&[other, "--side-by-side"]).err().unwrap();
            assert!(error.contains("--side-by-side only applies"), "{error}");
        }
        assert!(USAGE.contains("[--side-by-side]"));
        assert!(USAGE.contains("RubylightService"));
        assert!(USAGE.contains("uninstalls Vibepollo"));
    }
    #[test]
    fn repair_drivers_names_both_drivers_unless_told_which() {
        use install::Driver::*;
        assert_eq!(
            parse(&["--repair-drivers"]).unwrap().drivers,
            [Display, Gamepad]
        );
        // As the service runs it: only the drivers it found missing.
        let service = parse(&["--repair-drivers", "--driver", "gamepad"]).unwrap();
        assert_eq!(service.drivers, [Gamepad]);
        assert!(!service.now);
        let both = parse(&[
            "--repair-drivers",
            "--driver",
            "display",
            "--driver",
            "GAMEPAD",
            "--now",
        ])
        .unwrap();
        assert_eq!(both.drivers, [Display, Gamepad]);
        assert!(both.now);
        let twice = parse(&[
            "--repair-drivers",
            "--driver",
            "display",
            "--driver",
            "display",
        ]);
        assert_eq!(twice.unwrap().drivers, [Display]);
        for wrong in [
            &["--repair-drivers", "--driver"][..],
            &["--repair-drivers", "--driver", "usbip"],
            &["--driver", "display"],
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
        assert!(parse(&[]).unwrap().drivers.is_empty());
        assert!(USAGE.contains("--repair-drivers [--driver display|gamepad]... [--now]"));
    }
    #[test]
    fn repair_runs_on_its_own() {
        let repair = parse(&["--repair"]).unwrap();
        assert!(repair.repair && !repair.quiet && !repair.repair_drivers);
        assert!(parse(&["--REPAIR", "--quiet"]).unwrap().quiet);
        for other in ["--uninstall", "--update", "--repair-drivers"] {
            let error = parse(&["--repair", other]).err().unwrap();
            assert_eq!(error, "--repair runs on its own");
        }
        let error = parse(&["--repair", "--side-by-side"]).err().unwrap();
        assert!(error.contains("--side-by-side only applies"), "{error}");
        assert!(USAGE.contains("rubylight-setup.exe --repair [--quiet]"));
        // Its own branch, before uninstalling or installing.
        let main = include_str!("main.rs");
        let branch = main.split("} else if args.repair {").nth(1).unwrap();
        assert!(
            branch
                .trim_start()
                .starts_with("repair::run_repair(args.quiet)")
        );
    }
    #[test]
    fn read_only_refusals_come_before_elevation_and_uac_decline_is_silent() {
        let main = include_str!("main.rs");
        let at = |needle: &str| main.find(needle).unwrap_or_else(|| panic!("{needle}"));
        // The GPU refusal and the payload-presence check are decided
        // before relaunching elevated, so neither costs a UAC prompt.
        assert!(at("installs.then(gpu::refusal)") < at("system::relaunch_elevated()"));
        assert!(at("payload::Payload::open()") < at("system::relaunch_elevated()"));
        // Declining UAC is 1223 with no error dialog behind it.
        assert!(main.contains("Ok(1223) =>"));
        assert!(main.contains("cancelled at the administrator prompt"));
        // One setup at a time; the service's unattended repair skips. A lock
        // that cannot be taken at all refuses too (fail closed), never a
        // continue-without-it warning.
        assert!(main.contains("system::try_setup_lock()"));
        assert!(main.contains("Another Rubylight setup is running"));
        assert!(main.contains("The setup-wide lock could not be taken"));
        // Built at runtime so this pin does not match its own source text.
        assert!(!main.contains(concat!("continuing without ", "it")));
        assert!(main.contains("args.repair_drivers && !args.now"));
        assert!(main.contains("system::sweep_stale_setup_tasks()"));
    }
    #[test]
    fn upgrades_preserve_declined_driver_choices_and_respect_cli_flags() {
        for (existing, no_disp, no_pad, disp_dec, pad_dec, expected) in [
            (false, false, false, true, true, (true, true)),
            (false, true, false, false, false, (false, true)),
            (true, false, false, true, false, (false, true)),
            (true, false, false, false, true, (true, false)),
            (true, false, false, true, true, (false, false)),
            (true, true, false, false, false, (false, true)),
            (true, false, true, false, false, (true, false)),
        ] {
            assert_eq!(
                initial_driver_choices(existing, no_disp, no_pad, disp_dec, pad_dec),
                expected
            );
        }
    }
}
