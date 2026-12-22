//! Windows inspection and safe one-click repair for the shared `usbip-win2` stack.
//!
//! Inspects `usbip.exe`, uninstall registry version, SCM driver services (`usbip2_ude`,
//! `usbip2_filter`), present `ROOT\USBIP_WIN2\UDE` PnP devnodes via `butterpollo_win_pnp`,
//! and stale legacy `usbip-win` v1 services and USB class filters.
//!
//! Repair reuses Rubylight's bounded PnP restart (`butterpollo_win_pnp::restart_verified_devnode`)
//! and the existing Authenticode + SHA-256 verified `drivers\usbip\install.ps1` offline package.

use anyhow::{Context, Result, bail};
use butterpollo_session::usbip_doctor::{
    DevnodeProbe, Diagnosis, EXPECTED_VERSION, LEGACY_SERVICE_NAMES, RepairOutcome, ServiceProbe,
    UsbipProbe, filter_legacy_entries,
};
use butterpollo_win_pnp::{
    RestartOutcome, devnode_status, registry_strings, restart_verified_devnode,
};
use std::{
    ffi::OsStr,
    io::Read,
    mem::size_of,
    os::windows::{
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            DIGCF_ALLCLASSES, DIGCF_PRESENT, DN_STARTED, HDEVINFO, SP_DEVINFO_DATA,
            SPDRP_HARDWAREID, SPDRP_SERVICE, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
            SetupDiGetClassDevsW,
        },
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SERVICE_ALREADY_RUNNING, HANDLE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
            },
            Registry::{
                HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_MULTI_SZ,
                REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
                RegSetValueExW,
            },
            Services::{
                ChangeServiceConfigW, CloseServiceHandle, DeleteService, ENUM_SERVICE_TYPE,
                OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW,
                QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
                SERVICE_CHANGE_CONFIG, SERVICE_CONTINUE_PENDING, SERVICE_DEMAND_START,
                SERVICE_DISABLED, SERVICE_ERROR, SERVICE_NO_CHANGE, SERVICE_PAUSE_PENDING,
                SERVICE_PAUSED, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
                SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING,
                SERVICE_STOPPED, StartServiceW,
            },
            Threading::{
                CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
                WaitForSingleObject,
            },
        },
    },
    core::{PCWSTR, w},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DELETE_ACCESS: u32 = 0x0001_0000;
const MAX_INSTALLER_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const INSTALLER_PIPE_GRACE: Duration = Duration::from_secs(2);
const USB_CLASS_KEY: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{36fc9e60-c465-11cf-8056-444553540000}";
const UNINSTALL_KEYS: &[&str] = &[
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{199505b0-b93d-4521-a8c7-897818e0205a}_is1",
    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\{199505b0-b93d-4521-a8c7-897818e0205a}_is1",
];
const VHCI_HARDWARE_IDS: &[&str] = &[r"ROOT\USBIP_WIN2\UDE"];
const VHCI_SERVICE_NAME: &str = "usbip2_ude";
const INSTALLER_TIMEOUT: Duration = Duration::from_secs(180);

struct DevInfoSet(HDEVINFO);
impl Drop for DevInfoSet {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned SetupAPI device information set closed once on drop.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn matches_vhci_devnode(hardware_ids: &[String], service: Option<&str>) -> bool {
    hardware_ids.iter().any(|id| {
        VHCI_HARDWARE_IDS
            .iter()
            .any(|expected| id.eq_ignore_ascii_case(expected))
    }) || service.is_some_and(|svc| svc.eq_ignore_ascii_case(VHCI_SERVICE_NAME))
}

fn enumerate_vhci_devnodes() -> Result<(DevInfoSet, Vec<(SP_DEVINFO_DATA, String)>)> {
    // SAFETY: static `ROOT` enumerator literal; read-only enumeration of present root devnodes.
    let handle =
        unsafe { SetupDiGetClassDevsW(None, w!("ROOT"), None, DIGCF_ALLCLASSES | DIGCF_PRESENT)? };
    let set = DevInfoSet(handle);
    let mut matches = Vec::new();
    for index in 0..1024u32 {
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: correctly sized `SP_DEVINFO_DATA` against live `set.0`.
        match unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut device) } {
            Ok(()) => {
                let hardware_ids =
                    registry_strings(set.0, &device, SPDRP_HARDWAREID).unwrap_or_default();
                let service = registry_strings(set.0, &device, SPDRP_SERVICE)
                    .ok()
                    .and_then(|values| values.into_iter().next());
                if matches_vhci_devnode(&hardware_ids, service.as_deref()) {
                    let matched_hwid = hardware_ids
                        .iter()
                        .find(|id| {
                            VHCI_HARDWARE_IDS
                                .iter()
                                .any(|expected| id.eq_ignore_ascii_case(expected))
                        })
                        .or_else(|| hardware_ids.first())
                        .cloned()
                        .unwrap_or_else(|| VHCI_HARDWARE_IDS[0].to_owned());
                    matches.push((device, matched_hwid));
                }
            }
            Err(error) if error.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok((set, matches))
}

struct ScHandle(SC_HANDLE);
impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null SCM/service handle closed once on drop.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

struct RegKey(HKEY);
impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned registry key handle closed once on drop.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn query_service(name: &str) -> ServiceProbe {
    // SAFETY: read-only SCM handle open and query; handles are closed by `ScHandle::drop`.
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return ServiceProbe::default();
        };
        let scm = ScHandle(scm);
        let wide = wide_nul(name);
        let Ok(svc) = OpenServiceW(
            scm.0,
            PCWSTR(wide.as_ptr()),
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
        ) else {
            return ServiceProbe::default();
        };
        let svc = ScHandle(svc);

        let mut status_buf = [0u8; size_of::<SERVICE_STATUS_PROCESS>()];
        let mut needed = 0u32;
        let (running, state) = if QueryServiceStatusEx(
            svc.0,
            SC_STATUS_PROCESS_INFO,
            Some(&mut status_buf),
            &mut needed,
        )
        .is_ok()
        {
            // SAFETY: `status_buf` is sized for `SERVICE_STATUS_PROCESS` and populated by Win32.
            let ssp =
                std::ptr::read_unaligned(status_buf.as_ptr().cast::<SERVICE_STATUS_PROCESS>());
            let state_name = match ssp.dwCurrentState {
                SERVICE_RUNNING => "running",
                SERVICE_STOPPED => "stopped",
                SERVICE_START_PENDING => "start_pending",
                SERVICE_STOP_PENDING => "stop_pending",
                SERVICE_PAUSED => "paused",
                SERVICE_PAUSE_PENDING => "pause_pending",
                SERVICE_CONTINUE_PENDING => "continue_pending",
                _ => "unknown",
            };
            (ssp.dwCurrentState == SERVICE_RUNNING, state_name.to_owned())
        } else {
            (false, "unknown".to_owned())
        };

        let mut cfg_buf = vec![0u8; 4096];
        let mut cfg_needed = 0u32;
        let disabled = QueryServiceConfigW(
            svc.0,
            Some(cfg_buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>()),
            cfg_buf.len() as u32,
            &mut cfg_needed,
        )
        .is_ok()
            && {
                // SAFETY: `cfg_buf` was populated by `QueryServiceConfigW`.
                let cfg =
                    std::ptr::read_unaligned(cfg_buf.as_ptr().cast::<QUERY_SERVICE_CONFIGW>());
                cfg.dwStartType == SERVICE_DISABLED
            };

        ServiceProbe {
            present: true,
            running,
            disabled,
            state,
        }
    }
}

fn read_multi_sz(subkey: &str, value_name: &str) -> Option<Vec<String>> {
    let key_w = wide_nul(subkey);
    let val_w = wide_nul(value_name);
    // SAFETY: read-only registry open and `REG_MULTI_SZ` query; handle closed by `RegKey::drop`.
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .ok()
        .ok()?;
        let hkey = RegKey(hkey);
        let mut reg_type = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        if RegQueryValueExW(
            hkey.0,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut size),
        ) != windows::Win32::Foundation::WIN32_ERROR(0)
            || reg_type != REG_MULTI_SZ
            || size == 0
        {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        RegQueryValueExW(
            hkey.0,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let words: Vec<u16> = buf[..(size as usize).min(buf.len())]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let list: Vec<String> = words
            .split(|c| *c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        Some(list)
    }
}

fn write_multi_sz(subkey: &str, value_name: &str, values: &[String]) -> Result<()> {
    let key_w = wide_nul(subkey);
    let val_w = wide_nul(value_name);
    // SAFETY: registry open/write/delete for one known USB class filter key; handle closed on drop.
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_w.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .ok()
        .with_context(|| format!("opening HKLM\\{subkey} for writing"))?;
        let hkey = RegKey(hkey);
        if values.is_empty() {
            let err = RegDeleteValueW(hkey.0, PCWSTR(val_w.as_ptr()));
            if err != windows::Win32::Foundation::WIN32_ERROR(0) && err != ERROR_FILE_NOT_FOUND {
                err.ok()?;
            }
            return Ok(());
        }
        let mut words: Vec<u16> = Vec::new();
        for item in values {
            words.extend(item.encode_utf16());
            words.push(0);
        }
        words.push(0);
        let bytes: Vec<u8> = words.into_iter().flat_map(u16::to_le_bytes).collect();
        RegSetValueExW(
            hkey.0,
            PCWSTR(val_w.as_ptr()),
            Some(0),
            REG_MULTI_SZ,
            Some(&bytes),
        )
        .ok()
        .with_context(|| format!("updating {value_name} under HKLM\\{subkey}"))?;
        Ok(())
    }
}

fn inspect_vhci_devnodes() -> Vec<DevnodeProbe> {
    let Ok((_set, candidates)) = enumerate_vhci_devnodes() else {
        return Vec::new();
    };
    candidates
        .into_iter()
        .map(|(dev, hardware_id)| {
            let (started, problem_code) = match devnode_status(dev.DevInst) {
                Ok((status, prob)) => ((status.0 & DN_STARTED.0) != 0, prob.0),
                Err(_) => (false, 0),
            };
            DevnodeProbe {
                hardware_id,
                problem_code,
                started,
            }
        })
        .collect()
}

fn installed_version() -> Option<String> {
    UNINSTALL_KEYS
        .iter()
        .find_map(|key| crate::steam::registry_string(HKEY_LOCAL_MACHINE, key, "DisplayVersion"))
}

fn check_no_reparse(path: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspecting {}", path.display()))?;
    if meta.file_attributes() & 0x400 != 0 {
        bail!(
            "{} is a reparse point; refusing to run installer script",
            path.display()
        );
    }
    Ok(())
}

/// Inspect the local PC's `usbip-win2` driver stack without modifying anything.
pub fn inspect(
    install_dir: &Path,
    usb_forwarding_enabled: bool,
    active_streams: usize,
    active_usb_attachments: usize,
) -> UsbipProbe {
    let client_exe = crate::input::usbip_exe();
    let ude_service = query_service("usbip2_ude");
    let filter_service = query_service("usbip2_filter");
    let vhci_devnodes = inspect_vhci_devnodes();

    let mut legacy_vhci_leftovers = Vec::new();
    for legacy in LEGACY_SERVICE_NAMES {
        if query_service(legacy).present {
            legacy_vhci_leftovers.push(format!("{legacy} (service)"));
        }
    }
    let remove_orphaned_v2 = !ude_service.present;
    for value_name in ["UpperFilters", "LowerFilters"] {
        if let Some(entries) = read_multi_sz(USB_CLASS_KEY, value_name) {
            let (_, removed) = filter_legacy_entries(&entries, remove_orphaned_v2);
            for item in removed {
                legacy_vhci_leftovers.push(format!("{item} ({value_name})"));
            }
        }
    }
    if remove_orphaned_v2 && filter_service.present {
        legacy_vhci_leftovers.push("usbip2_filter (orphaned service)".into());
    }

    let script = install_dir.join(r"drivers\usbip\install.ps1");
    let installer = install_dir.join(format!(r"drivers\usbip\USBip-{EXPECTED_VERSION}-x64.exe"));
    let installer_bundle_present = script.is_file() && installer.is_file();

    UsbipProbe {
        usb_forwarding_enabled,
        client_exe_present: client_exe.is_some(),
        client_exe_path: client_exe.map(|p| p.to_string_lossy().into_owned()),
        installed_version: installed_version(),
        expected_version: EXPECTED_VERSION.to_owned(),
        ude_service,
        filter_service,
        vhci_devnodes,
        legacy_vhci_leftovers,
        installer_bundle_present,
        active_streams,
        active_usb_attachments,
    }
}

/// Execute the safe repair plan computed by [`butterpollo_session::usbip_doctor::diagnose`].
pub fn repair(install_dir: &Path, diagnosis: &Diagnosis) -> Result<RepairOutcome> {
    let mut outcome = RepairOutcome::default();
    let plan = &diagnosis.plan;
    if !plan.has_actions() {
        outcome.notes.push("No repair actions were needed.".into());
        return Ok(outcome);
    }

    // Step 1: Clean stale legacy usbip-win v1 filter entries and services.
    if plan.clean_legacy_leftovers {
        let remove_orphaned_v2 = !diagnosis.probe.ude_service.present;
        for value_name in ["UpperFilters", "LowerFilters"] {
            if let Some(entries) = read_multi_sz(USB_CLASS_KEY, value_name) {
                let (kept, removed) = filter_legacy_entries(&entries, remove_orphaned_v2);
                if !removed.is_empty() {
                    write_multi_sz(USB_CLASS_KEY, value_name, &kept)?;
                    outcome.repaired = true;
                    outcome.restart_required = true;
                    outcome.steps.push(format!(
                        "Removed stale USB {value_name} entries: {}",
                        removed.join(", ")
                    ));
                }
            }
        }
        for legacy in LEGACY_SERVICE_NAMES {
            if delete_service_if_present(legacy)? {
                outcome.repaired = true;
                outcome
                    .steps
                    .push(format!("Removed stale legacy service {legacy}"));
            }
        }
        if remove_orphaned_v2 && delete_service_if_present("usbip2_filter")? {
            outcome.repaired = true;
            outcome
                .steps
                .push("Removed orphaned usbip2_filter service".into());
        }
    }

    repair_driver_steps(
        plan,
        &mut outcome,
        || set_service_demand_start("usbip2_ude"),
        || start_service("usbip2_ude"),
        restart_vhci_devnodes,
        || run_bundled_installer(install_dir),
    )?;

    crate::input::invalidate_usbip_cache();
    Ok(outcome)
}

fn restart_vhci_devnodes(outcome: &mut RepairOutcome) -> Result<()> {
    let Ok((set, candidates)) = enumerate_vhci_devnodes() else {
        return Ok(());
    };
    for (dev, hwid) in candidates {
        let mut attempted = false;
        let res = restart_verified_devnode(
            set.0,
            &dev,
            |_set, d: &SP_DEVINFO_DATA| {
                Ok(devnode_status(d.DevInst)
                    .map(|(st, prob)| prob.0 != 0 || (st.0 & DN_STARTED.0) == 0)
                    .unwrap_or(false))
            },
            &mut attempted,
        )?;
        match res {
            RestartOutcome::Restarted => {
                outcome.repaired = true;
                outcome
                    .steps
                    .push(format!("Restarted PnP virtual controller ({hwid})"));
            }
            RestartOutcome::DeferredUntilReboot | RestartOutcome::RequiresSetupOrReboot => {
                outcome.repaired = true;
                outcome.restart_required = true;
                outcome.steps.push(format!(
                    "Queued PnP restart for {hwid} (Windows restart required)"
                ));
            }
            RestartOutcome::NotEligible => {}
        }
    }
    Ok(())
}

fn repair_driver_steps(
    plan: &butterpollo_session::usbip_doctor::RepairPlan,
    outcome: &mut RepairOutcome,
    mut set_demand_start: impl FnMut() -> Result<()>,
    mut start_ude: impl FnMut() -> Result<()>,
    mut restart_devnodes: impl FnMut(&mut RepairOutcome) -> Result<()>,
    mut run_installer: impl FnMut() -> Result<bool>,
) -> Result<()> {
    // Step 2: Switch `usbip2_ude` to demand-start before PnP/installer steps so Windows can load
    // the driver when its devnode restarts, and do not abort early on StartServiceW failure while
    // devnode restart or installer repair is still pending.
    let mut ude_started = false;
    if plan.enable_ude_service {
        set_demand_start()?;
        match start_ude() {
            Ok(()) => {
                ude_started = true;
                outcome.repaired = true;
                outcome
                    .steps
                    .push("Re-enabled and started usbip2_ude driver service".into());
            }
            Err(error) if plan.restart_vhci_devnode || plan.run_installer => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "usbip2_ude did not start before devnode/installer repair; continuing"
                );
            }
            Err(error) => return Err(error),
        }
    }

    // Step 3: Restart failed/disabled PnP virtual host controller devnode via SetupAPI.
    if plan.restart_vhci_devnode {
        restart_devnodes(outcome)?;
    }

    // Step 4: Run the verified bundled offline `usbip-win2` installer script.
    if plan.run_installer {
        let restart = run_installer()?;
        outcome.repaired = true;
        outcome.restart_required |= restart;
        outcome
            .steps
            .push("Ran verified bundled usbip-win2 installer".into());
    }

    // Step 5: Retry starting `usbip2_ude` after devnode restart or installer completion unless
    // Windows requires a reboot before the driver can load.
    if plan.enable_ude_service && !ude_started {
        match start_ude() {
            Ok(()) => {
                outcome.repaired = true;
                outcome
                    .steps
                    .push("Re-enabled and started usbip2_ude driver service".into());
            }
            Err(_) if outcome.restart_required => {
                outcome.repaired = true;
                outcome.steps.push(
                    "Re-enabled usbip2_ude driver service (start pending Windows restart)".into(),
                );
            }
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

fn delete_service_if_present(name: &str) -> Result<bool> {
    // SAFETY: deletes one known stale legacy USB/IP service by exact name; handles closed on drop.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .context("opening Service Control Manager")?;
        let scm = ScHandle(scm);
        let wide = wide_nul(name);
        let Ok(svc) = OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), DELETE_ACCESS) else {
            return Ok(false);
        };
        let svc = ScHandle(svc);
        DeleteService(svc.0).with_context(|| format!("deleting legacy service {name}"))?;
        Ok(true)
    }
}

fn set_service_demand_start(name: &str) -> Result<()> {
    // SAFETY: sets start type to demand-start for one known driver service; handles closed on drop.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .context("opening Service Control Manager")?;
        let scm = ScHandle(scm);
        let wide = wide_nul(name);
        let svc = OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), SERVICE_CHANGE_CONFIG)
            .with_context(|| format!("opening service {name}"))?;
        let svc = ScHandle(svc);
        ChangeServiceConfigW(
            svc.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            SERVICE_DEMAND_START,
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
        .with_context(|| format!("enabling service {name}"))?;
        Ok(())
    }
}

fn start_service(name: &str) -> Result<()> {
    // SAFETY: starts one known driver service; handles closed on drop.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .context("opening Service Control Manager")?;
        let scm = ScHandle(scm);
        let wide = wide_nul(name);
        let svc = OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), SERVICE_START)
            .with_context(|| format!("opening service {name}"))?;
        let svc = ScHandle(svc);
        if let Err(error) = StartServiceW(svc.0, None)
            && error.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult()
        {
            return Err(error).with_context(|| format!("starting service {name}"));
        }
        Ok(())
    }
}

fn windows_powershell_exe() -> Result<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let exe = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    check_no_reparse(&exe)?;
    anyhow::ensure!(
        exe.is_file(),
        "Windows PowerShell was not found at {}",
        exe.display()
    );
    Ok(exe)
}

struct InstallerJob(OwnedHandle);

impl InstallerJob {
    fn new() -> Result<Self> {
        // SAFETY: `limits` is a live local matching the passed size; the created handle is owned once.
        unsafe {
            let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0);
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetInformationJobObject(
                HANDLE(job.as_raw_handle()),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(Self(job))
        }
    }

    fn adopt(&self, child: &std::process::Child) -> Result<()> {
        // SAFETY: `self.0` is a live job handle and `child` owns its process handle across this call.
        unsafe {
            AssignProcessToJobObject(
                HANDLE(self.0.as_raw_handle()),
                HANDLE(child.as_raw_handle()),
            )?;
        }
        resume_process_threads(child.id())
    }

    fn terminate(&self) -> Result<()> {
        // SAFETY: `self.0` is an owned job handle valid for `&self`.
        unsafe { TerminateJobObject(HANDLE(self.0.as_raw_handle()), 1)? };
        Ok(())
    }
}

fn resume_process_threads(pid: u32) -> Result<()> {
    // SAFETY: `entry` has `dwSize` set and every OS handle is wrapped once in `OwnedHandle`.
    unsafe {
        let snapshot =
            OwnedHandle::from_raw_handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?.0);
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = 0u32;
        let mut more = Thread32First(HANDLE(snapshot.as_raw_handle()), &mut entry).is_ok();
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OwnedHandle::from_raw_handle(
                    OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)?.0,
                );
                if ResumeThread(HANDLE(thread.as_raw_handle())) == u32::MAX {
                    return Err(windows::core::Error::from_thread().into());
                }
                resumed += 1;
            }
            more = Thread32Next(HANDLE(snapshot.as_raw_handle()), &mut entry).is_ok();
        }
        anyhow::ensure!(resumed > 0, "process {pid} has no thread to resume");
        Ok(())
    }
}

struct BoundedCommandOutput {
    timed_out: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn read_pipe_capped(mut pipe: impl Read, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = limit.saturating_sub(kept.len());
                if room > 0 {
                    kept.extend_from_slice(&chunk[..read.min(room)]);
                }
            }
        }
    }
    kept
}

fn run_command_bounded(
    command: &mut Command,
    program_label: &str,
    timeout: Duration,
    pipe_grace: Duration,
) -> Result<BoundedCommandOutput> {
    let job = InstallerJob::new()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED.0)
        .spawn()
        .with_context(|| format!("starting {program_label}"))?;

    if let Err(error) = job.adopt(&child) {
        let _ = job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).with_context(|| format!("attaching {program_label} to job object"));
    }

    // Drain stdout/stderr over a bounded channel instead of unconditional thread joins so a
    // grandchild holding pipes open cannot hang the installer past timeout or pipe_grace.
    let (tx, rx) = mpsc::channel::<(usize, Vec<u8>)>();
    let mut reader_count = 0usize;
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        reader_count += 1;
        std::thread::spawn(move || {
            let _ = tx.send((0, read_pipe_capped(stdout, MAX_INSTALLER_OUTPUT_BYTES)));
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = tx.clone();
        reader_count += 1;
        std::thread::spawn(move || {
            let _ = tx.send((1, read_pipe_capped(stderr, MAX_INSTALLER_OUTPUT_BYTES)));
        });
    }
    drop(tx);

    let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: `child` owns its process handle for the entire bounded wait.
    let wait = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), timeout_ms) };
    if wait == WAIT_TIMEOUT {
        let _ = job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        return Ok(BoundedCommandOutput {
            timed_out: true,
            code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
    }
    if wait != WAIT_OBJECT_0 {
        let error = windows::core::Error::from_thread();
        let _ = job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).with_context(|| format!("waiting for {program_label}"));
    }

    let status = child.wait()?;
    // End any descendant still inside the job once the installer exits so its inherited pipe
    // ends close immediately and stdout/stderr drain without stalling on lingering helpers.
    let _ = job.terminate();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let grace_deadline = Instant::now() + pipe_grace;
    for _ in 0..reader_count {
        let remaining = grace_deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok((0, bytes)) => stdout = bytes,
            Ok((1, bytes)) => stderr = bytes,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(BoundedCommandOutput {
        timed_out: false,
        code: status.code(),
        stdout,
        stderr,
    })
}

fn interpret_installer_output(output: BoundedCommandOutput) -> Result<bool> {
    if output.timed_out {
        bail!("Bundled USB/IP installer timed out after 180 seconds.");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output.code.unwrap_or(-1);
    if code == 0 || code == 3010 {
        let restart = code == 3010 || stdout.contains("RESTART_REQUIRED");
        return Ok(restart);
    }
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    bail!("Bundled USB/IP installer failed (exit code {code}): {detail}");
}

fn run_bundled_installer(install_dir: &Path) -> Result<bool> {
    let drivers = install_dir.join("drivers");
    let usbip_dir = drivers.join("usbip");
    let script = usbip_dir.join("install.ps1");
    if !script.is_file() {
        bail!(
            "Bundled USB/IP installer script is missing ({}). Run the complete Rubylight installer to add it.",
            script.display()
        );
    }
    check_no_reparse(install_dir)?;
    check_no_reparse(&drivers)?;
    check_no_reparse(&usbip_dir)?;
    check_no_reparse(&script)?;
    let powershell = windows_powershell_exe()?;

    let mut command = Command::new(&powershell);
    command.args([
        OsStr::new("-NoProfile"),
        OsStr::new("-NonInteractive"),
        OsStr::new("-ExecutionPolicy"),
        OsStr::new("Bypass"),
        OsStr::new("-File"),
        script.as_os_str(),
        OsStr::new("-Repair"),
    ]);
    let output = run_command_bounded(
        &mut command,
        &powershell.display().to_string(),
        INSTALLER_TIMEOUT,
        INSTALLER_PIPE_GRACE,
    )?;
    interpret_installer_output(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_session::usbip_doctor::RepairPlan;

    #[test]
    fn matches_vhci_devnode_accepts_usbip_win2_hwid_and_service_and_rejects_others() {
        assert!(matches_vhci_devnode(&[r"ROOT\USBIP_WIN2\UDE".into()], None));
        assert!(matches_vhci_devnode(
            &[r"root\Usbip_Win2\ude".into()],
            Some("other")
        ));
        assert!(matches_vhci_devnode(
            &[r"ROOT\CUSTOM\0000".into()],
            Some("usbip2_ude")
        ));
        assert!(matches_vhci_devnode(&[], Some("USBIP2_UDE")));

        assert!(!matches_vhci_devnode(
            &[r"ROOT\USB\0000".into()],
            Some("usbhub")
        ));
        assert!(!matches_vhci_devnode(
            &[r"ROOT\USBIP_WIN\VHCI".into()],
            Some("usbip_vhci")
        ));
        assert!(!matches_vhci_devnode(
            &[r"ROOT\USBIP_WIN\VHCI".into()],
            Some("usbip_vhci_ude")
        ));
        assert!(!matches_vhci_devnode(
            &[r"ROOT\USBIP2_UDE".into()],
            Some("usbip2_filter")
        ));
        assert!(!matches_vhci_devnode(&[], None));
    }

    #[test]
    fn timeout_kills_grandchild_holding_pipes_without_deadlocking() {
        let mut command = Command::new(r"C:\Windows\System32\cmd.exe");
        command.args([
            "/d",
            "/c",
            "start /b ping -n 30 127.0.0.1 & ping -n 30 127.0.0.1",
        ]);
        let started = Instant::now();
        let output = run_command_bounded(
            &mut command,
            "cmd.exe",
            Duration::from_millis(250),
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timeout wait hung for {:?}",
            started.elapsed()
        );
        let err = interpret_installer_output(output).unwrap_err();
        assert!(err.to_string().contains("timed out after 180 seconds"));
    }

    #[test]
    fn exited_installer_does_not_hang_if_grandchild_keeps_pipes_open() {
        let mut command = Command::new(r"C:\Windows\System32\cmd.exe");
        command.args([
            "/d",
            "/c",
            "start /b ping -n 30 127.0.0.1 & echo RESTART_REQUIRED",
        ]);
        let started = Instant::now();
        let output = run_command_bounded(
            &mut command,
            "cmd.exe",
            Duration::from_secs(10),
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(!output.timed_out);
        assert_eq!(output.code, Some(0));
        assert!(interpret_installer_output(output).unwrap());
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "pipe drain hung for {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn normal_installer_exit_captures_output_and_restart_codes() {
        let mut ok_cmd = Command::new(r"C:\Windows\System32\cmd.exe");
        ok_cmd.args(["/d", "/c", "echo RESTART_REQUIRED"]);
        let output = run_command_bounded(
            &mut ok_cmd,
            "cmd.exe",
            Duration::from_secs(10),
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(interpret_installer_output(output).unwrap());

        assert!(
            interpret_installer_output(BoundedCommandOutput {
                timed_out: false,
                code: Some(3010),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
            .unwrap()
        );
        let failed = interpret_installer_output(BoundedCommandOutput {
            timed_out: false,
            code: Some(5),
            stdout: b"stdout detail".to_vec(),
            stderr: b"stderr detail".to_vec(),
        })
        .unwrap_err();
        assert!(failed.to_string().contains("stderr detail"), "{failed}");
    }

    #[test]
    fn repair_continues_when_ude_start_fails_before_devnode_restart_or_installer() {
        // Disabled PnP devnode causes initial StartServiceW("usbip2_ude") to fail,
        // devnode restart enables it, and post-step start succeeds.
        let plan = RepairPlan {
            enable_ude_service: true,
            restart_vhci_devnode: true,
            ..Default::default()
        };
        let mut outcome = RepairOutcome::default();
        let devnode_restarted = std::cell::Cell::new(false);
        let mut start_calls = 0usize;
        repair_driver_steps(
            &plan,
            &mut outcome,
            || Ok(()),
            || {
                start_calls += 1;
                if !devnode_restarted.get() {
                    bail!("starting service usbip2_ude failed (devnode disabled)");
                }
                Ok(())
            },
            |out| {
                devnode_restarted.set(true);
                out.repaired = true;
                out.steps.push("Restarted PnP virtual controller".into());
                Ok(())
            },
            || unreachable!("installer not in plan"),
        )
        .unwrap();
        assert_eq!(start_calls, 2);
        assert!(devnode_restarted.get());
        assert!(outcome.repaired);
        assert!(!outcome.restart_required);
        assert_eq!(
            outcome.steps,
            [
                "Restarted PnP virtual controller",
                "Re-enabled and started usbip2_ude driver service"
            ]
        );

        // Installer run requiring reboot suppresses post-step StartServiceW failure cleanly.
        let installer_plan = RepairPlan {
            enable_ude_service: true,
            run_installer: true,
            ..Default::default()
        };
        let mut outcome = RepairOutcome::default();
        let mut ran_installer = false;
        repair_driver_steps(
            &installer_plan,
            &mut outcome,
            || Ok(()),
            || bail!("no devnode until reboot"),
            |_| unreachable!(),
            || {
                ran_installer = true;
                Ok(true)
            },
        )
        .unwrap();
        assert!(ran_installer);
        assert!(outcome.repaired);
        assert!(outcome.restart_required);
        assert_eq!(
            outcome.steps,
            [
                "Ran verified bundled usbip-win2 installer",
                "Re-enabled usbip2_ude driver service (start pending Windows restart)"
            ]
        );
    }

    #[test]
    fn repair_fails_when_ude_start_fails_without_recovery_or_after_recovery() {
        let solo_plan = RepairPlan {
            enable_ude_service: true,
            ..Default::default()
        };
        let mut outcome = RepairOutcome::default();
        let err = repair_driver_steps(
            &solo_plan,
            &mut outcome,
            || Ok(()),
            || bail!("start failed"),
            |_| unreachable!(),
            || unreachable!(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("start failed"));

        let devnode_plan = RepairPlan {
            enable_ude_service: true,
            restart_vhci_devnode: true,
            ..Default::default()
        };
        let mut outcome = RepairOutcome::default();
        let mut restarted = false;
        let err = repair_driver_steps(
            &devnode_plan,
            &mut outcome,
            || Ok(()),
            || bail!("still cannot start"),
            |_| {
                restarted = true;
                Ok(())
            },
            || unreachable!(),
        )
        .unwrap_err();
        assert!(restarted);
        assert!(err.to_string().contains("still cannot start"));
    }
}
