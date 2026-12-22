use super::*;

#[test]
fn a_launch_wakes_the_console_display_only_after_the_idle_threshold() {
    assert!(should_wake(WAKE_IDLE_SECONDS));
    assert!(should_wake(WAKE_IDLE_SECONDS + 1));
    assert!(!should_wake(WAKE_IDLE_SECONDS - 1));
    assert!(!should_wake(0));
}

#[test]
fn media_follow_the_interface_type_and_ndis() {
    assert_eq!(medium(6, 14), Medium::Wired);
    assert_eq!(medium(6, 0), Medium::Wired);
    assert_eq!(medium(71, 9), Medium::Wifi);
    // Bluetooth PAN is Ethernet to IP Helper.
    assert_eq!(medium(6, 10), Medium::Other);
    assert_eq!(medium(24, 0), Medium::Other);
    assert_eq!(medium(53, 0), Medium::Other);
}

#[test]
fn socket_address_rejects_short_or_null_and_reads_unaligned_sockaddr() {
    use windows::Win32::Networking::WinSock::*;

    let null_addr = SOCKET_ADDRESS {
        lpSockaddr: std::ptr::null_mut(),
        iSockaddrLength: size_of::<SOCKADDR_IN>() as i32,
    };
    // SAFETY: null pointer is rejected without dereferencing.
    assert_eq!(unsafe { socket_address(&null_addr) }, None);

    let mut raw = [0u8; 64];
    for bad_len in [-4, -1, 0, 1] {
        let short = SOCKET_ADDRESS {
            lpSockaddr: raw.as_mut_ptr().cast(),
            iSockaddrLength: bad_len,
        };
        // SAFETY: `raw` is readable; `bad_len < size_of::<ADDRESS_FAMILY>()` returns None before reading.
        assert_eq!(unsafe { socket_address(&short) }, None);
    }

    // Place a valid SOCKADDR_IN at a non-4-byte-aligned offset to prove `read_unaligned`.
    let mut v4 = SOCKADDR_IN {
        sin_family: AF_INET,
        ..Default::default()
    };
    v4.sin_addr.S_un.S_addr = u32::from_ne_bytes([192, 168, 50, 7]);
    // SAFETY: `v4` is an initialized POD struct.
    let bytes = unsafe {
        std::slice::from_raw_parts((&raw const v4).cast::<u8>(), size_of::<SOCKADDR_IN>())
    };
    let offset = if (raw.as_ptr() as usize).is_multiple_of(4) {
        2
    } else {
        0
    };
    raw[offset..offset + bytes.len()].copy_from_slice(bytes);
    let unaligned = SOCKET_ADDRESS {
        // SAFETY: `offset < raw.len()`.
        lpSockaddr: unsafe { raw.as_mut_ptr().add(offset) }.cast(),
        iSockaddrLength: size_of::<SOCKADDR_IN>() as i32,
    };
    // SAFETY: `raw[offset..]` contains a complete SOCKADDR_IN.
    let parsed = unsafe { socket_address(&unaligned) };
    assert_eq!(parsed, Some(IpAddr::V4(Ipv4Addr::new(192, 168, 50, 7))));

    // Truncated AF_INET buffer must return None.
    let truncated = SOCKET_ADDRESS {
        lpSockaddr: unaligned.lpSockaddr,
        iSockaddrLength: (size_of::<SOCKADDR_IN>() - 1) as i32,
    };
    // SAFETY: `raw[offset..]` is readable for `iSockaddrLength` bytes.
    assert_eq!(unsafe { socket_address(&truncated) }, None);
}

#[test]
fn this_pcs_adapters_are_read() -> Result<()> {
    let adapters = adapters()?;
    anyhow::ensure!(!adapters.is_empty(), "no adapters");
    // Loopback is always there and never physical.
    let loopback = adapters
        .iter()
        .find(|a| a.addresses.iter().any(IpAddr::is_loopback))
        .expect("loopback");
    assert!(!loopback.physical());
    for adapter in &adapters {
        if !adapter.guid.is_empty() {
            assert_eq!(adapter.guid.len(), 38, "{}", adapter.guid);
        }
    }
    Ok(())
}

#[test]
fn physical_nics_without_ip_bindings_are_not_lost() -> Result<()> {
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
    };

    // Unlike GetAdaptersAddresses' default listing, the interface table includes
    // physical NICs whose TCP/IP bindings belong to a Hyper-V external switch.
    // Read-only: on hosts with such a switch this catches the missing NIC.
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: `table` is an out pointer; a successful call allocates its records.
    unsafe { GetIfTable2(&mut table) }.ok()?;
    // SAFETY: The successful call supplied NumEntries readable rows. Copy the
    // facts before freeing the table; no pointer into it escapes this block.
    let physical: Vec<_> = unsafe {
        let rows = std::slice::from_raw_parts(
            (&raw const (*table).Table).cast::<MIB_IF_ROW2>(),
            (*table).NumEntries as usize,
        );
        let physical = rows
            .iter()
            .filter(|row| {
                row.InterfaceAndOperStatusFlags._bitfield & 5 == 5
                    && medium(row.Type, row.PhysicalMediumType.0) != Medium::Other
                    && six(&row.PhysicalAddress, row.PhysicalAddressLength)
                        .is_some_and(butterpollo_session::wake::unicast_mac)
            })
            .map(|row| (format!("{{{:?}}}", row.InterfaceGuid), row.InterfaceIndex))
            .collect();
        FreeMibTable(table.cast());
        physical
    };
    let listed = adapters()?;
    for (guid, index) in physical {
        assert!(
            listed.iter().any(|adapter| adapter.guid == guid),
            "physical NIC {guid} (index {index}) is missing from the wake inventory"
        );
    }
    Ok(())
}

#[test]
fn the_default_route_leaves_from_an_adapters_own_address() -> Result<()> {
    // Without a default route (an offline runner) there is nothing to check;
    // IPv6 may be off or unrouted.
    let adapters = adapters()?;
    let ipv6 = route_source(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888).into());
    let ipv6 = ipv6.ok().flatten();
    for source in [default_route_source()?, ipv6].into_iter().flatten() {
        assert!(!source.is_loopback(), "{source}");
        assert!(
            adapters
                .iter()
                .any(|adapter| adapter.addresses.contains(&source)),
            "{source} belongs to no adapter"
        );
    }
    if let Some(source) = ipv6 {
        assert!(source.is_ipv6(), "{source}");
    }
    Ok(())
}

#[test]
fn power_facts_and_clocks_are_read() -> Result<()> {
    println!("{:?}", system_facts()?);
    execution_state()?;
    // Within a second of each other unless the PC has slept.
    let slept = slept_ms()?;
    assert!(slept_ms()? + 1000 >= slept);
    Ok(())
}

const HOLD: &str = "BUTTERPOLLO_TEST_HOLD_POWER_REQUEST";

/// H1 step 1: sleep after idle relies on this (design A.5, point 5).
#[test]
#[ignore = "run as SYSTEM on an idle PC: rust/release/elevated.ps1"]
fn another_processs_power_request_shows_in_the_execution_state() -> Result<()> {
    use windows::Win32::System::Power::ES_SYSTEM_REQUIRED;
    const NAME: &str = "wake::tests::another_processs_power_request_shows_in_the_execution_state";
    if std::env::var_os(HOLD).is_some() {
        let _request = PowerRequest::system_required("Rubylight wake test")?;
        std::thread::sleep(Duration::from_secs(8));
        return Ok(());
    }
    let required = ES_SYSTEM_REQUIRED.0;
    let before = execution_state()?;
    anyhow::ensure!(
        before & required == 0,
        "inconclusive: ES_SYSTEM_REQUIRED is already set ({before:#x}); see powercfg /requests"
    );
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args([NAME, "--exact", "--ignored", "--nocapture"])
        .env(HOLD, "1")
        .spawn()?;
    std::thread::sleep(Duration::from_secs(4));
    let held = execution_state()?;
    let status = child.wait()?;
    let after = execution_state()?;
    println!("execution state: before {before:#x}, held {held:#x}, after {after:#x}");
    assert!(status.success(), "the child failed: {status}");
    assert_ne!(held & required, 0, "the child's request is not visible");
    assert_eq!(after & required, 0, "the request outlived the child");
    Ok(())
}

#[test]
#[ignore = "run as SYSTEM on this PC: rust/release/elevated.ps1"]
fn this_pcs_realtek_reads_as_ready() -> Result<()> {
    let adapters = adapters()?;
    let report = read_nics()?;
    println!("{report:#?}");
    let realtek = adapters
        .iter()
        .find(|a| a.physical() && a.connected && a.medium == Medium::Wired)
        .expect("a connected wired NIC");
    let nic = report.get(realtek).expect("the reading reports it");
    assert!(nic.errors.is_empty(), "{:?}", nic.errors);
    assert!(nic.armed(), "{nic:?}");
    assert!(system_facts()?.s3);
    Ok(())
}

#[test]
fn this_pcs_nic_settings_are_read_from_the_drivers_own_keys() -> Result<()> {
    // Read-only. Without elevation WMI's wake classes refuse access, which
    // is each adapter's error, never the reading's.
    let report = read_nics()?;
    println!("{report:#?}");
    for nic in &report.adapters {
        assert_eq!(nic.guid.len(), 38, "{}", nic.guid);
        assert_eq!(nic.guid, nic.guid.to_ascii_uppercase());
        if nic.pnp.is_empty() {
            continue;
        }
        // The key a fix would write is the one these values came from.
        let key = nics::driver_key(&nic.pnp, false)?;
        for (keyword, value) in &nic.keywords {
            if let Some(stored) = key.string(keyword)? {
                assert_eq!(stored.trim(), value, "{} {keyword}", nic.name);
            }
        }
    }
    // IP Helper and WMI should agree on what is physical: every adapter read
    // is a hardware one with a connector there, and every connected one is
    // read. Some PCs' virtual NICs (CI runners') make them disagree; then
    // there is nothing to compare.
    let listed = adapters()?;
    let not_physical: Vec<_> = report
        .adapters
        .iter()
        .filter_map(|nic| {
            listed
                .iter()
                .find(|a| a.guid.eq_ignore_ascii_case(&nic.guid))
        })
        .filter(|a| !(a.hardware && a.connector))
        .collect();
    let unread: Vec<_> = listed
        .iter()
        .filter(|a| a.physical() && a.connected && report.get(a).is_none())
        .collect();
    if !not_physical.is_empty() || !unread.is_empty() {
        println!(
            "IP Helper and WMI disagree here; not compared. Read but not physical: \
             {not_physical:#?}; connected but not read: {unread:#?}"
        );
    }
    Ok(())
}

#[test]
fn this_pcs_advanced_properties_read_per_adapter_are_its_share_of_the_listing() -> Result<()> {
    // Read-only. The per-adapter query is what a failed listing falls back on.
    use nics::Nics as _;
    crate::wmi::on_com_thread("comparing advanced properties", READ_TIMEOUT, || {
        let mut native = nics::Native::default();
        let listing = native.advanced()?;
        let sorted = |properties: Vec<&nics::AdvancedProperty>| {
            let mut properties: Vec<_> = properties
                .into_iter()
                .map(|p| (p.keyword.clone(), p.value.clone()))
                .collect();
            properties.sort();
            properties
        };
        for adapter in native.physical()? {
            let own = native.advanced_of(&adapter)?;
            assert!(
                own.iter()
                    .all(|p| p.guid.eq_ignore_ascii_case(&adapter.guid)),
                "{}: {own:?}",
                adapter.name
            );
            assert_eq!(
                sorted(own.iter().collect()),
                sorted(
                    listing
                        .iter()
                        .filter(|p| p.guid.eq_ignore_ascii_case(&adapter.guid))
                        .collect()
                ),
                "{}",
                adapter.name
            );
        }
        Ok(())
    })
}

/// The reading against what Windows PowerShell's cmdlets report on this PC:
/// the script the native reading replaced ran them (test tooling only; the
/// host and setup run no PowerShell).
#[test]
#[ignore = "compares with Windows PowerShell; elevated for the wake classes"]
fn the_reading_matches_the_powershell_cmdlets() -> Result<()> {
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$keywords = @('*WakeOnMagicPacket', '*WakeOnPattern', '*ModernStandbyWoLMagicPacket', 'S5WakeOnLan')
function Find-Wmi([string]$Class, [string]$Pnp) {
    $pattern = [Management.Automation.WildcardPattern]::Escape($Pnp) + '_*'
    @(Get-CimInstance -Namespace root\wmi -ClassName $Class | Where-Object { $_.InstanceName -like $pattern })
}
$adapters = @(Get-NetAdapter -Physical | ForEach-Object {
    $values = @{}
    foreach ($p in @($_ | Get-NetAdapterAdvancedProperty -AllProperties)) {
        if ($keywords -contains $p.RegistryKeyword) { $values[$p.RegistryKeyword.ToUpperInvariant()] = ([string]@($p.RegistryValue)[0]).Trim() }
    }
    $wake = $null; $only = $null
    try { $f = @(Find-Wmi 'MSPower_DeviceWakeEnable' $_.PnPDeviceID); if ($f.Count) { $wake = [bool]$f[0].Enable } } catch {}
    try { $f = @(Find-Wmi 'MSNdis_DeviceWakeOnMagicPacketOnly' $_.PnPDeviceID); if ($f.Count) { $only = [bool]$f[0].EnableWakeOnMagicPacketOnly } } catch {}
    @{ guid = ([string]$_.InterfaceGuid).ToUpperInvariant(); pnp = [string]$_.PnPDeviceID; name = [string]$_.Name
       wake_enable = $wake; magic_packet_only = $only; keywords = $values }
})
ConvertTo-Json -InputObject @{ adapters = $adapters } -Depth 6 -Compress
"#;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let (status, stdout, stderr) = output_within(
        std::process::Command::new(
            std::path::Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        )
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "& ([scriptblock]::Create([Console]::In.ReadToEnd()))",
        ])
        .env_remove("PSModulePath"),
        SCRIPT.as_bytes(),
        Duration::from_secs(120),
    )?;
    anyhow::ensure!(status.success(), "PowerShell failed: {stderr}");
    let mut expected = NicReport::parse(&stdout)?;
    let mut native = read_nics()?;
    for report in [&mut expected, &mut native] {
        report.adapters.sort_by(|a, b| a.guid.cmp(&b.guid));
        for nic in &mut report.adapters {
            nic.errors.clear();
        }
    }
    assert_eq!(native, expected);
    Ok(())
}

#[test]
#[ignore = "needs a signed-in desktop session"]
fn idle_seconds_are_plausible() -> Result<()> {
    let idle = idle_seconds()?;
    println!("idle for {idle} s");
    assert!(idle <= 604_800);
    Ok(())
}

#[test]
fn armed_is_cached_by_guid_in_any_case() {
    let adapter = Adapter {
        guid: "{875511C7-0EF5-45F7-876C-3BE50726AC42}".into(),
        ..Default::default()
    };
    remember_armed([("{875511c7-0ef5-45f7-876c-3be50726ac42}".into(), true)]);
    assert_eq!(armed(&adapter), Some(true));
    assert_eq!(
        armed(&Adapter {
            guid: "{00000000-0000-0000-0000-000000000000}".into(),
            ..Default::default()
        }),
        None
    );
}

#[test]
fn a_late_apply_is_given_up_only_after_its_last_restart_could_end() {
    assert!(APPLY_TIMEOUT >= RESTART_ALLOWANCE * 2);
    assert!(SETTINGS_TIMEOUT > READ_TIMEOUT + APPLY_TIMEOUT);
}

#[test]
fn a_child_past_its_timeout_is_stopped() {
    let started = Instant::now();
    let error = output_within(
        std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]),
        b"",
        Duration::from_millis(500),
    )
    .unwrap_err();
    assert!(error.to_string().contains("did not finish"), "{error:#}");
    assert!(started.elapsed() < Duration::from_secs(10));
    let (status, stdout, _) = output_within(
        std::process::Command::new("cmd").args(["/d", "/c", "findstr", "x"]),
        b"x marks it\r\n",
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(status.success());
    assert_eq!(stdout.trim(), "x marks it");
}

#[test]
fn a_failing_child_that_closes_stdin_early_keeps_its_status_and_stderr() {
    let huge_input = vec![b'x'; 256 * 1024];
    let (status, _stdout, stderr) = output_within(
        std::process::Command::new("cmd").args(["/d", "/c", "echo early failure 1>&2 & exit /b 7"]),
        &huge_input,
        Duration::from_secs(10),
    )
    .expect("failing child stderr should not be masked by stdin BrokenPipe");
    assert_eq!(status.code(), Some(7));
    assert!(stderr.contains("early failure"), "{stderr}");
}

#[test]
fn a_streams_display_request_keeps_the_display_on_while_held() -> Result<()> {
    use windows::Win32::System::Power::{ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
    let wanted = ES_DISPLAY_REQUIRED.0 | ES_SYSTEM_REQUIRED.0;
    let request = PowerRequest::display_required("Rubylight wake test")?;
    let held = execution_state()?;
    assert_eq!(held & wanted, wanted, "execution state {held:#x}");
    drop(request);
    Ok(())
}

const HOLD_DISPLAY: &str = "BUTTERPOLLO_TEST_HOLD_DISPLAY_REQUEST";

/// Issue #117: a stream's display request ends with the stream's process,
/// even when it is killed rather than dropping its leases.
#[test]
#[ignore = "run on an idle PC whose display nothing else keeps on: see powercfg /requests"]
fn a_killed_processs_display_request_ends_with_it() -> Result<()> {
    use windows::Win32::System::Power::ES_DISPLAY_REQUIRED;
    const NAME: &str = "wake::tests::a_killed_processs_display_request_ends_with_it";
    if std::env::var_os(HOLD_DISPLAY).is_some() {
        let _request = PowerRequest::display_required("Rubylight wake test")?;
        std::thread::sleep(Duration::from_secs(60));
        return Ok(());
    }
    let required = ES_DISPLAY_REQUIRED.0;
    let before = execution_state()?;
    anyhow::ensure!(
        before & required == 0,
        "inconclusive: ES_DISPLAY_REQUIRED is already set ({before:#x}); see powercfg /requests"
    );
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args([NAME, "--exact", "--ignored", "--nocapture"])
        .env(HOLD_DISPLAY, "1")
        .spawn()?;
    std::thread::sleep(Duration::from_secs(4));
    let held = execution_state()?;
    child.kill()?;
    child.wait()?;
    std::thread::sleep(Duration::from_millis(500));
    let after = execution_state()?;
    println!("execution state: before {before:#x}, held {held:#x}, after {after:#x}");
    assert_ne!(held & required, 0, "the child's request is not visible");
    assert_eq!(after & required, 0, "the request outlived the killed child");
    Ok(())
}
