//! Pure diagnostics and repair planning for the shared `usbip-win2` driver stack.
//!
//! Evaluates a [`UsbipProbe`] (client executable, uninstall version, `usbip2_ude` and
//! `usbip2_filter` services, PnP virtual hub devnodes, and stale legacy `usbip-win` v1
//! filter/service leftovers) into plain-language [`Finding`]s and a safe [`RepairPlan`].

use serde::{Deserialize, Serialize};

/// Pinned `usbip-win2` version bundled with Rubylight (`rust/drivers/usbip/package.ps1`).
pub const EXPECTED_VERSION: &str = "0.9.8.1";

/// Legacy `usbip-win` v1 service and class-filter names known to conflict with `usbip-win2`.
pub const LEGACY_SERVICE_NAMES: &[&str] = &["usbip_vhci", "usbip_vhci_ude", "usbip_stub"];

/// Overall health verdict of the USB/IP stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Healthy,
    NeedsRepair,
    NotInstalled,
    RestartRequired,
}

/// Severity of an individual diagnostic finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Ok,
    Warning,
    Error,
}

/// Windows SCM state for a single USB/IP driver service.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceProbe {
    pub present: bool,
    pub running: bool,
    pub disabled: bool,
    pub state: String,
}

/// Present PnP devnode state for `usbip2_ude` virtual host controller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevnodeProbe {
    pub hardware_id: String,
    pub problem_code: u32,
    pub started: bool,
}

/// Raw inspection data collected from Windows Registry, SCM, SetupAPI, and install folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbipProbe {
    pub usb_forwarding_enabled: bool,
    pub client_exe_path: Option<String>,
    pub client_exe_present: bool,
    pub installed_version: Option<String>,
    pub expected_version: String,
    pub ude_service: ServiceProbe,
    pub filter_service: ServiceProbe,
    pub vhci_devnodes: Vec<DevnodeProbe>,
    pub legacy_vhci_leftovers: Vec<String>,
    pub installer_bundle_present: bool,
    pub active_streams: usize,
    pub active_usb_attachments: usize,
}

impl Default for UsbipProbe {
    fn default() -> Self {
        Self {
            usb_forwarding_enabled: false,
            client_exe_path: None,
            client_exe_present: false,
            installed_version: None,
            expected_version: EXPECTED_VERSION.to_owned(),
            ude_service: ServiceProbe::default(),
            filter_service: ServiceProbe::default(),
            vhci_devnodes: Vec::new(),
            legacy_vhci_leftovers: Vec::new(),
            installer_bundle_present: false,
            active_streams: 0,
            active_usb_attachments: 0,
        }
    }
}

/// A single plain-language diagnostic finding shown in the Console UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub code: String,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub fixable: bool,
}

/// Concrete repair actions selected by [`diagnose`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairPlan {
    pub clean_legacy_leftovers: bool,
    pub enable_ude_service: bool,
    pub restart_vhci_devnode: bool,
    pub run_installer: bool,
}

impl RepairPlan {
    pub fn has_actions(&self) -> bool {
        self.clean_legacy_leftovers
            || self.enable_ude_service
            || self.restart_vhci_devnode
            || self.run_installer
    }
}

/// Complete diagnosis returned by `GET /api/usb/doctor`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnosis {
    pub status: HealthStatus,
    pub summary: String,
    pub can_repair: bool,
    pub repair_blocked_reason: Option<String>,
    pub findings: Vec<Finding>,
    pub plan: RepairPlan,
    pub probe: UsbipProbe,
}

/// Result of running one-click repair (`POST /api/usb/doctor/repair`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairOutcome {
    pub repaired: bool,
    pub restart_required: bool,
    pub steps: Vec<String>,
    pub notes: Vec<String>,
}

/// Compare dotted numeric versions (e.g. `"0.9.7.0"` < `"0.9.8.1"`).
pub fn version_older_than(installed: &str, expected: &str) -> bool {
    let parse = |s: &str| -> Vec<u32> {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|part| {
                part.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let mut a = parse(installed);
    let mut b = parse(expected);
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a < b
}

/// Partition a Windows class `UpperFilters` / `LowerFilters` `REG_MULTI_SZ` list into
/// `(kept, removed)`, removing ONLY known stale legacy USB/IP filter entries (and optionally
/// an orphaned `usbip2_filter` when `usbip2_ude` is absent) while preserving every other
/// Windows filter driver untouched.
pub fn filter_legacy_entries(
    entries: &[String],
    remove_orphaned_usbip2_filter: bool,
) -> (Vec<String>, Vec<String>) {
    let mut kept = Vec::with_capacity(entries.len());
    let mut removed = Vec::new();
    for entry in entries {
        let trimmed = entry.trim();
        let is_legacy = LEGACY_SERVICE_NAMES
            .iter()
            .any(|name| trimmed.eq_ignore_ascii_case(name));
        let is_orphaned_v2 =
            remove_orphaned_usbip2_filter && trimmed.eq_ignore_ascii_case("usbip2_filter");
        if is_legacy || is_orphaned_v2 {
            removed.push(entry.clone());
        } else {
            kept.push(entry.clone());
        }
    }
    (kept, removed)
}

/// Diagnose a [`UsbipProbe`] into plain-language findings and a concrete safe [`RepairPlan`].
pub fn diagnose(probe: &UsbipProbe) -> Diagnosis {
    let mut findings = Vec::new();
    let mut plan = RepairPlan::default();
    let mut restart_required = false;

    // 1. Legacy usbip-win v1 / stale filter leftovers.
    if !probe.legacy_vhci_leftovers.is_empty() {
        plan.clean_legacy_leftovers = true;
        findings.push(Finding {
            code: "legacy_vhci_leftovers".into(),
            severity: Severity::Error,
            title: "Stale legacy USB/IP filter or service detected".into(),
            detail: format!(
                "Found legacy USB/IP leftovers ({}) that can conflict with usbip-win2. Repair removes these stale entries without affecting other USB drivers.",
                probe.legacy_vhci_leftovers.join(", ")
            ),
            fixable: true,
        });
    }

    // 2. Installation presence & completeness.
    let any_installed =
        probe.client_exe_present || probe.ude_service.present || probe.installed_version.is_some();
    if !any_installed {
        if probe.installer_bundle_present {
            plan.run_installer = true;
        }
        findings.push(Finding {
            code: "not_installed".into(),
            severity: Severity::Warning,
            title: "usbip-win2 driver is not installed".into(),
            detail: if probe.installer_bundle_present {
                "Install usbip-win2 to enable USB device forwarding, Steam Deck controllers, and DualSense USB haptics.".into()
            } else {
                "The bundled usbip-win2 installer is missing from this installation folder. Run the full Rubylight installer to add it.".into()
            },
            fixable: probe.installer_bundle_present,
        });
    } else if !probe.client_exe_present || !probe.ude_service.present {
        if probe.installer_bundle_present {
            plan.run_installer = true;
        }
        let missing = match (probe.client_exe_present, probe.ude_service.present) {
            (false, true) => {
                "usbip.exe client binary is missing while the usbip2_ude service is registered"
            }
            (true, false) => {
                "the usbip2_ude kernel driver service is missing while usbip.exe is present"
            }
            _ => "usbip-win2 installation is incomplete",
        };
        findings.push(Finding {
            code: "incomplete_install".into(),
            severity: Severity::Error,
            title: "Incomplete usbip-win2 installation".into(),
            detail: format!(
                "{missing}. {}",
                if probe.installer_bundle_present {
                    "One-click repair can reinstall the verified usbip-win2 package."
                } else {
                    "Run the complete Rubylight installer to restore the missing components."
                }
            ),
            fixable: probe.installer_bundle_present,
        });
    } else {
        // 3. Service health (`usbip2_ude`).
        if probe.ude_service.disabled {
            plan.enable_ude_service = true;
            findings.push(Finding {
                code: "ude_service_disabled".into(),
                severity: Severity::Error,
                title: "usbip2_ude driver service is disabled".into(),
                detail: "Windows will not start the USB/IP virtual host controller while its service is disabled. Repair re-enables and starts it.".into(),
                fixable: true,
            });
        } else if !probe.ude_service.running {
            plan.enable_ude_service = true;
            findings.push(Finding {
                code: "ude_service_stopped".into(),
                severity: Severity::Warning,
                title: "usbip2_ude driver service is not running".into(),
                detail: format!(
                    "Current service state is '{}'. Repair starts the driver service and checks the virtual USB hub.",
                    if probe.ude_service.state.is_empty() {
                        "stopped"
                    } else {
                        &probe.ude_service.state
                    }
                ),
                fixable: true,
            });
        }

        // 4. PnP virtual host controller devnode health.
        const CM_PROB_NEED_RESTART: u32 = 14;
        const CM_PROB_DISABLED: u32 = 22;
        if probe.vhci_devnodes.is_empty() {
            if probe.installer_bundle_present {
                plan.run_installer = true;
            }
            findings.push(Finding {
                code: "vhci_devnode_missing".into(),
                severity: Severity::Error,
                title: "USB/IP virtual host controller device is missing".into(),
                detail: "The usbip2_ude virtual USB controller is not enumerated in Device Manager. Repair reinstalls or re-registers the virtual hub.".into(),
                fixable: probe.installer_bundle_present,
            });
        } else {
            for dev in &probe.vhci_devnodes {
                if dev.problem_code == CM_PROB_NEED_RESTART {
                    restart_required = true;
                    findings.push(Finding {
                        code: "vhci_restart_required".into(),
                        severity: Severity::Warning,
                        title: "Windows restart required to finish USB/IP setup".into(),
                        detail: format!(
                            "Device {} reports Windows problem code 14 (restart required).",
                            dev.hardware_id
                        ),
                        fixable: false,
                    });
                } else if dev.problem_code != 0 || !dev.started {
                    plan.restart_vhci_devnode = true;
                    let explanation = if dev.problem_code == CM_PROB_DISABLED {
                        "disabled in Device Manager (code 22)".to_owned()
                    } else if dev.problem_code != 0 {
                        format!("reporting Device Manager problem code {}", dev.problem_code)
                    } else {
                        "not started".to_owned()
                    };
                    findings.push(Finding {
                        code: "vhci_devnode_problem".into(),
                        severity: Severity::Error,
                        title: "USB/IP virtual host controller has a Windows device error".into(),
                        detail: format!(
                            "Device {} is {explanation}. Repair restarts the virtual controller via Windows PnP.",
                            dev.hardware_id
                        ),
                        fixable: true,
                    });
                }
            }
        }

        // 5. Version currency check.
        if let Some(installed) = &probe.installed_version
            && version_older_than(installed, &probe.expected_version)
        {
            if probe.installer_bundle_present {
                plan.run_installer = true;
            }
            findings.push(Finding {
                code: "outdated_version".into(),
                severity: Severity::Warning,
                title: format!("Older usbip-win2 version installed ({installed})"),
                detail: format!(
                    "Rubylight ships usbip-win2 {}. Repair updates the shared driver to the verified release.",
                    probe.expected_version
                ),
                fixable: probe.installer_bundle_present,
            });
        }
    }

    let status = if restart_required {
        HealthStatus::RestartRequired
    } else if !any_installed && probe.legacy_vhci_leftovers.is_empty() {
        HealthStatus::NotInstalled
    } else if findings.is_empty() {
        HealthStatus::Healthy
    } else {
        HealthStatus::NeedsRepair
    };

    if status == HealthStatus::Healthy {
        let ver = probe
            .installed_version
            .as_deref()
            .unwrap_or(&probe.expected_version);
        findings.push(Finding {
            code: "healthy".into(),
            severity: Severity::Ok,
            title: "USB/IP driver stack is healthy".into(),
            detail: format!(
                "usbip-win2 ({ver}), the usbip2_ude service, and the virtual USB controller are ready with no legacy conflicts."
            ),
            fixable: false,
        });
    }

    let repair_blocked_reason = if !plan.has_actions() {
        None
    } else if restart_required {
        Some("Restart Windows to finish activating the USB/IP virtual controller.".into())
    } else if probe.active_streams > 0 || probe.active_usb_attachments > 0 {
        Some("End active streams and detach forwarded USB devices before repairing USB/IP.".into())
    } else {
        None
    };

    let can_repair = !restart_required && plan.has_actions() && repair_blocked_reason.is_none();

    let summary = match status {
        HealthStatus::Healthy => "USB/IP driver and virtual hub are healthy.".into(),
        HealthStatus::NotInstalled => {
            if probe.installer_bundle_present {
                "usbip-win2 is not installed. One-click repair can install it.".into()
            } else {
                "usbip-win2 is not installed and the bundled installer is missing.".into()
            }
        }
        HealthStatus::RestartRequired => {
            "Restart Windows to finish activating the USB/IP virtual controller.".into()
        }
        HealthStatus::NeedsRepair => {
            let count = findings
                .iter()
                .filter(|f| f.severity != Severity::Ok)
                .count();
            if count == 1 {
                "1 USB/IP issue found.".into()
            } else {
                format!("{count} USB/IP issues found.")
            }
        }
    };

    Diagnosis {
        status,
        summary,
        can_repair,
        repair_blocked_reason,
        findings,
        plan,
        probe: probe.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_probe() -> UsbipProbe {
        UsbipProbe {
            usb_forwarding_enabled: true,
            client_exe_path: Some(r"C:\Program Files\USBip\usbip.exe".into()),
            client_exe_present: true,
            installed_version: Some("0.9.8.1".into()),
            expected_version: EXPECTED_VERSION.into(),
            ude_service: ServiceProbe {
                present: true,
                running: true,
                disabled: false,
                state: "running".into(),
            },
            filter_service: ServiceProbe {
                present: false,
                running: false,
                disabled: false,
                state: "not_installed".into(),
            },
            vhci_devnodes: vec![DevnodeProbe {
                hardware_id: r"ROOT\USBIP_WIN2\UDE".into(),
                problem_code: 0,
                started: true,
            }],
            legacy_vhci_leftovers: vec![],
            installer_bundle_present: true,
            active_streams: 0,
            active_usb_attachments: 0,
        }
    }

    #[test]
    fn healthy_stack_reports_healthy_with_no_repair_actions() {
        let diag = diagnose(&healthy_probe());
        assert_eq!(diag.status, HealthStatus::Healthy);
        assert!(!diag.can_repair);
        assert!(!diag.plan.has_actions());
        assert_eq!(diag.findings.len(), 1);
        assert_eq!(diag.findings[0].severity, Severity::Ok);
    }

    #[test]
    fn not_installed_with_bundle_offers_one_click_install() {
        let probe = UsbipProbe {
            installer_bundle_present: true,
            ..Default::default()
        };
        let diag = diagnose(&probe);
        assert_eq!(diag.status, HealthStatus::NotInstalled);
        assert!(diag.can_repair);
        assert!(diag.plan.run_installer);
    }

    #[test]
    fn legacy_leftovers_and_disabled_devnode_plan_targeted_repair() {
        let mut probe = healthy_probe();
        probe.legacy_vhci_leftovers = vec!["usbip_vhci (service)".into()];
        probe.vhci_devnodes[0].problem_code = 22;
        probe.vhci_devnodes[0].started = false;
        let diag = diagnose(&probe);
        assert_eq!(diag.status, HealthStatus::NeedsRepair);
        assert!(diag.can_repair);
        assert!(diag.plan.clean_legacy_leftovers);
        assert!(diag.plan.restart_vhci_devnode);
        assert!(!diag.plan.run_installer);
    }

    #[test]
    fn active_streams_block_repair_safely() {
        let mut probe = healthy_probe();
        probe.ude_service.disabled = true;
        probe.ude_service.running = false;
        probe.active_streams = 1;
        let diag = diagnose(&probe);
        assert_eq!(diag.status, HealthStatus::NeedsRepair);
        assert!(!diag.can_repair);
        assert!(diag.repair_blocked_reason.is_some());
    }

    #[test]
    fn problem_code_14_reports_restart_required() {
        let mut probe = healthy_probe();
        probe.vhci_devnodes[0].problem_code = 14;
        probe.vhci_devnodes[0].started = false;
        let diag = diagnose(&probe);
        assert_eq!(diag.status, HealthStatus::RestartRequired);
        assert!(!diag.can_repair);

        // Even when usbip2_ude is not running yet (adding enable_ude_service to the plan),
        // RestartRequired must keep can_repair = false and explain why repair is blocked.
        probe.ude_service.running = false;
        probe.ude_service.state = "stopped".into();
        let diag_stopped = diagnose(&probe);
        assert_eq!(diag_stopped.status, HealthStatus::RestartRequired);
        assert!(diag_stopped.plan.has_actions());
        assert!(!diag_stopped.can_repair);
        assert!(diag_stopped.repair_blocked_reason.is_some());
    }

    #[test]
    fn filter_legacy_entries_preserves_unrelated_windows_filters() {
        let entries: Vec<String> = [
            "kbdclass",
            "usbip_vhci",
            "MyCustomFilter",
            "USBIP_VHCI_UDE",
            "usbip2_filter",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let (kept, removed) = filter_legacy_entries(&entries, false);
        assert_eq!(kept, vec!["kbdclass", "MyCustomFilter", "usbip2_filter"]);
        assert_eq!(removed, vec!["usbip_vhci", "USBIP_VHCI_UDE"]);

        let (kept_orphan, removed_orphan) = filter_legacy_entries(&entries, true);
        assert_eq!(kept_orphan, vec!["kbdclass", "MyCustomFilter"]);
        assert_eq!(
            removed_orphan,
            vec!["usbip_vhci", "USBIP_VHCI_UDE", "usbip2_filter"]
        );
    }

    #[test]
    fn version_comparison_handles_dotted_versions() {
        assert!(version_older_than("0.9.7.5", "0.9.8.1"));
        assert!(version_older_than("v0.9.8", "0.9.8.1"));
        assert!(!version_older_than("0.9.8.1", "0.9.8.1"));
        assert!(!version_older_than("0.9.9.0", "0.9.8.1"));
    }
}
