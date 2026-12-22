//! `rubylight-setup.exe --repair`: a one-shot repair of the installed
//! Rubylight, made only of what setup already does elsewhere. It starts the
//! service again when it is stopped or its host does not answer (or puts
//! the service back when only the Apps entry and package remain), sets the
//! virtual display and gamepad drivers up again from the installation
//! (without the service's daily limit, but never a driver left out at
//! install), puts back the Windows Firewall rule and the Start menu
//! shortcut, trusts the console's certificate root and lists Rubylight in
//! Apps again. A step that fails does not stop the next; the result lists
//! what was done and what failed.
use crate::{
    detect,
    install::{self, Driver, RepairRun},
    log::line,
    system, ui,
    ui::Progress,
};
use anyhow::{Context, Result};
use std::path::Path;

/// The Rubylight service as the repair finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    /// It runs, and its host answers.
    Answers,
    /// It runs (or is starting), but its host does not answer within the
    /// time an installation gives it to start.
    Silent,
    /// It is stopped, or stuck stopping.
    Stopped,
}
/// A step of the repair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Start the service (unless it is disabled), once a stop that hangs has
    /// ended, and wait for its host.
    StartService,
    /// Stop the service whose host does not answer, then start it again.
    RestartService,
    /// Set the drivers up again ([`install::repair_drivers_in`]).
    Drivers,
    /// The firewall rule and the Start menu shortcut
    /// ([`install::refresh_entries`]).
    Entries,
    /// Trust the console certificate root the host made
    /// ([`install::trust_console`]).
    TrustConsole,
    /// List Rubylight in Apps again from its package manifest
    /// ([`install::register`]).
    Register,
}
/// Drivers eligible for `--repair` on `build` (omitting the IddCx 1.10
/// virtual display driver below Windows 11 23H2 build 22631).
pub(crate) fn repairable_drivers(build: Option<u32>) -> Vec<Driver> {
    Driver::ALL
        .into_iter()
        .filter(|driver| *driver != Driver::Display || system::virtual_display_supported(build))
        .collect()
}

/// The steps of a repair, in order. The service comes first: the driver
/// repair refuses a host that runs but does not answer.
pub fn plan(service: Service) -> Vec<Step> {
    let mut steps = match service {
        Service::Answers => Vec::new(),
        Service::Silent => vec![Step::RestartService],
        Service::Stopped => vec![Step::StartService],
    };
    steps.extend([
        Step::Drivers,
        Step::Entries,
        Step::TrustConsole,
        Step::Register,
    ]);
    steps
}

/// What the repair did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Windows must restart to finish.
    pub restart: bool,
    /// What was done, in order.
    pub done: Vec<String>,
    /// What failed, in order.
    pub problems: Vec<String>,
}
impl Outcome {
    /// The heading of the result.
    pub fn heading(&self) -> &'static str {
        if self.problems.is_empty() {
            "Rubylight is repaired"
        } else {
            "Rubylight could not be repaired completely"
        }
    }
    /// The result's text: what was done, then what failed.
    pub fn text(&self) -> String {
        let mut parts = self.done.clone();
        parts.extend(self.problems.iter().cloned());
        if self.restart {
            parts.push("Restart Windows to finish setting up the drivers.".into());
        }
        parts.join("\n\n")
    }
    /// Setup's exit code: 1 when a step failed, 3010 when Windows must
    /// restart, else 0.
    pub fn exit_code(&self) -> i32 {
        if !self.problems.is_empty() {
            1
        } else if self.restart {
            3010
        } else {
            0
        }
    }
}

/// `--repair`, with the progress window unless `quiet`; returns setup's exit
/// code. Setup has already elevated itself, as for every other mode.
pub fn run_repair(quiet: bool) -> i32 {
    match ui::progress(
        crate::TITLE,
        "Repairing Rubylight",
        quiet,
        move |progress| repair(&progress),
    ) {
        Ok(outcome) => {
            for line_text in outcome.done.iter().chain(&outcome.problems) {
                line(format!("repair: {line_text}"));
            }
            if !quiet {
                ui::finished(
                    crate::TITLE,
                    outcome.heading(),
                    &outcome.text(),
                    outcome.problems.is_empty(),
                    None,
                );
            }
            outcome.exit_code()
        }
        Err(error) => crate::failed(quiet, "Rubylight could not be repaired", &error),
    }
}
/// Find the installation from its service and run the [`plan`].
fn repair(progress: &Progress) -> Result<Outcome> {
    let service = detect::service();
    // The service's name alone proves nothing (`detect::service` falls
    // back to ApolloService): only a service running Rubylight's own
    // program is Rubylight's to repair, and another host's service of
    // that name is neither stopped nor pointed elsewhere.
    let program = system::service_program(service);
    let (install, reinstall_service) = match program.as_deref() {
        Some(program) if detect::our_service(program) => (
            system::win32_path(program.parent().context("the service has no folder")?)?,
            false,
        ),
        Some(program) => anyhow::bail!(
            "the {service} service runs {}, which is not Rubylight, so setup cannot repair Rubylight as that service; run the Rubylight installer",
            program.display()
        ),
        None => {
            // No service, but the Apps entry and package may remain (a
            // deleted service, a failed install): repair reinstalls the
            // service from that folder instead of giving up. The folder
            // must hold a readable package manifest and the service.
            let folder = detect::scan()
                .butterpollo
                .and_then(|product| product.location)
                .filter(|folder| {
                    crate::payload::manifest(folder).is_ok()
                        && folder.join("butterpollo-service.exe").is_file()
                })
                .context("Rubylight is not installed here; run the Rubylight installer")?;
            (system::win32_path(&folder)?, true)
        }
    };
    let profile = install::profile();
    // Read and run scripts as an administrator/SYSTEM below: verified and
    // locked down first, rejecting any reparse points under install\drivers.
    install::prepare_profile(&profile, true)
        .context("checking the Rubylight settings folder before repairing")?;
    install::prepare_install(&install)
        .context("checking the Rubylight installation folder before repairing")?;
    install::verify_drivers_tree(&install)
        .context("checking the Rubylight driver scripts before repairing")?;
    if reinstall_service {
        system::install_service(
            service,
            "Rubylight",
            "Streams games and the desktop to Moonlight and Artemis clients.",
            &install.join("butterpollo-service.exe"),
        )
        .context("putting back the Rubylight service")?;
        line(format!("repair: put back the {service} service"));
    }
    progress.set("Checking the Rubylight service…");
    let found = if !system::service_running(service) {
        Service::Stopped
    } else if install::wait_ready(install::probe(&profile), None).is_ok() {
        Service::Answers
    } else {
        Service::Silent
    };
    line(format!("repair: the service {service} is {found:?}"));
    let mut outcome = Outcome::default();
    for step in plan(found) {
        let done = match step {
            Step::StartService | Step::RestartService => {
                progress.set("Starting the Rubylight service…");
                // Ends a stop that hangs, or the service whose host is silent.
                system::stop_service(service)
                    .and_then(|()| start(service, &profile, &mut outcome.problems))
                    .map(|started| {
                        started.then(|| "The Rubylight service was started again.".to_owned())
                    })
            }
            Step::Drivers => {
                let drivers = repairable_drivers(system::windows_build());
                install::repair_drivers_in(&install, progress, RepairRun::Repair, &drivers).map(
                    |repair| {
                        outcome.restart |= repair.restart;
                        Some(repair.text())
                    },
                )
            }
            Step::Entries => {
                progress.set("Repairing the firewall rule and the Start menu shortcut…");
                let before = outcome.problems.len();
                install::refresh_entries(&install, &mut outcome.problems);
                Ok((outcome.problems.len() == before).then(|| {
                    "The Windows Firewall rule and the Start menu shortcut are in place.".to_owned()
                }))
            }
            Step::TrustConsole => {
                progress.set("Trusting the console certificate…");
                install::trust_console(&profile)
                    .map(|()| Some("The console's certificate root is trusted.".to_owned()))
            }
            Step::Register => {
                progress.set("Listing Rubylight in Apps…");
                (|| -> Result<()> {
                    let entries = crate::payload::manifest(&install)?;
                    install::register(&install, &entries)
                })()
                .map(|()| Some("Rubylight is listed in Apps.".to_owned()))
            }
        };
        match done {
            Ok(done) => outcome.done.extend(done),
            Err(error) => outcome.problems.push(format!("{error:#}")),
        }
    }
    Ok(outcome)
}
/// Start the service unless it is disabled (a note says so) and wait for its
/// host to answer. Returns whether it was started.
fn start(service: &str, profile: &Path, problems: &mut Vec<String>) -> Result<bool> {
    if !system::start_service_unless_disabled(service)? {
        problems.push(crate::update::DISABLED_WARNING.into());
        return Ok(false);
    }
    install::wait_ready(install::probe(profile), None)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_repair_starts_a_stuck_service_before_it_repairs_the_drivers() {
        assert_eq!(
            plan(Service::Answers),
            [
                Step::Drivers,
                Step::Entries,
                Step::TrustConsole,
                Step::Register
            ],
            "a service whose host answers is left running"
        );
        assert_eq!(
            plan(Service::Stopped),
            [
                Step::StartService,
                Step::Drivers,
                Step::Entries,
                Step::TrustConsole,
                Step::Register
            ]
        );
        assert_eq!(
            plan(Service::Silent),
            [
                Step::RestartService,
                Step::Drivers,
                Step::Entries,
                Step::TrustConsole,
                Step::Register
            ]
        );
    }
    #[test]
    fn the_result_says_what_was_done_and_what_failed() {
        let mut outcome = Outcome {
            restart: false,
            done: vec!["The virtual display and gamepad drivers were set up again.".into()],
            problems: Vec::new(),
        };
        assert_eq!(outcome.heading(), "Rubylight is repaired");
        assert_eq!(outcome.exit_code(), 0);
        outcome.restart = true;
        assert_eq!(outcome.exit_code(), 3010);
        assert!(
            outcome
                .text()
                .ends_with("Restart Windows to finish setting up the drivers.")
        );
        outcome
            .problems
            .push("The Windows Firewall rule could not be updated: denied".into());
        assert_eq!(outcome.exit_code(), 1);
        assert_eq!(
            outcome.heading(),
            "Rubylight could not be repaired completely"
        );
        let text = outcome.text();
        assert!(text.starts_with("The virtual display"), "{text}");
        assert!(text.contains("\n\nThe Windows Firewall rule"), "{text}");
    }
    #[test]
    fn repair_checks_the_install_folder_and_driver_scripts_before_running_steps() {
        let source = include_str!("repair.rs");
        let repair_fn = source.split("fn repair(").nth(1).unwrap();
        let prepare_install = repair_fn
            .find("install::prepare_install(&install)")
            .unwrap();
        let verify_drivers = repair_fn
            .find("install::verify_drivers_tree(&install)")
            .unwrap();
        let drivers_step = repair_fn.find("install::repair_drivers_in(").unwrap();
        assert!(prepare_install < drivers_step);
        assert!(verify_drivers < drivers_step);
    }
}
