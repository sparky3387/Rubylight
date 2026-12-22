//! Wake-on-LAN and sleep on Windows: adapter facts, NIC wake settings, power capabilities and suspend (`docs/wake-and-audio-design.md`).
use anyhow::{Context, Result};
use butterpollo_session::wake::{Adapter, ApplyReport, FixPlan, Medium, NicReport, SystemFacts};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::RwLock,
    time::{Duration, Instant},
};

/// Every adapter Windows knows, with the facts the MAC policy and the NIC
/// report need.
pub fn adapters() -> Result<Vec<Adapter>> {
    use windows::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS},
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::AF_UNSPEC,
    };
    let mut size = 15000u32;
    for _ in 0..3 {
        anyhow::ensure!(
            size <= 1024 * 1024,
            "network interface table exceeds its limit"
        );
        let mut storage = vec![0u64; (size as usize).div_ceil(8)];
        let first = storage.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `storage` is 8-byte aligned, at least `size` bytes long, and outlives the call.
        let status = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                // A Hyper-V external switch owns the IP bindings; the physical NIC
                // beneath it still supplies the MAC that can wake the PC.
                GAA_FLAG_INCLUDE_ALL_INTERFACES
                    | GAA_FLAG_SKIP_ANYCAST
                    | GAA_FLAG_SKIP_MULTICAST
                    | GAA_FLAG_SKIP_DNS_SERVER,
                None,
                Some(first),
                &mut size,
            )
        };
        if status == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if status == ERROR_NO_DATA.0 {
            return Ok(Vec::new());
        }
        if status != ERROR_SUCCESS.0 {
            return Err(std::io::Error::from_raw_os_error(status as i32).into());
        }
        let mut adapters = Vec::new();
        // SAFETY: GetAdaptersAddresses filled `storage`, still alive, with linked records; each
        // sockaddr is converted only within its reported length; `interface` is a local.
        unsafe {
            let mut adapter = first;
            while let Some(row) = adapter.as_ref() {
                let mut interface = MIB_IF_ROW2 {
                    InterfaceLuid: row.Luid,
                    ..Default::default()
                };
                // Without statistics: avoid per-adapter driver counter queries when only the
                // interface metadata and flags are read.
                let entry = GetIfEntry2Ex(MibIfEntryNormalWithoutStatistics, &mut interface).0 == 0;
                let flags = if entry {
                    interface.InterfaceAndOperStatusFlags._bitfield
                } else {
                    0
                };
                let mut ipv4 = Vec::new();
                let mut addresses = Vec::new();
                let mut unicast = row.FirstUnicastAddress;
                while let Some(ip) = unicast.as_ref() {
                    if let Some(address) = socket_address(&ip.Address) {
                        if let IpAddr::V4(v4) = address {
                            ipv4.push((v4, ip.OnLinkPrefixLength));
                        }
                        addresses.push(address);
                    }
                    unicast = ip.Next;
                }
                let guid = interface.InterfaceGuid;
                adapters.push(Adapter {
                    index: row.Anonymous1.Anonymous.IfIndex,
                    guid: if entry {
                        format!("{{{guid:?}}}")
                    } else {
                        String::new()
                    },
                    name: row.FriendlyName.to_string().unwrap_or_default(),
                    mac: six(&row.PhysicalAddress, row.PhysicalAddressLength),
                    permanent: entry
                        .then(|| {
                            six(
                                &interface.PermanentPhysicalAddress,
                                interface.PhysicalAddressLength,
                            )
                        })
                        .flatten(),
                    hardware: flags & 1 != 0,
                    connector: flags & 4 != 0,
                    medium: medium(row.IfType, interface.PhysicalMediumType.0),
                    connected: row.OperStatus == IfOperStatusUp,
                    metric: row.Ipv4Metric,
                    ipv4,
                    addresses,
                });
                adapter = row.Next;
            }
        }
        return Ok(adapters);
    }
    anyhow::bail!("network interfaces changed during enumeration")
}

/// Ethernet (`IF_TYPE_ETHERNET_CSMACD`) unless NDIS names another medium,
/// as Bluetooth PAN does; Wi-Fi is `IF_TYPE_IEEE80211`.
fn medium(if_type: u32, physical: i32) -> Medium {
    const UNSPECIFIED: i32 = 0;
    const ETHERNET: i32 = 14;
    match (if_type, physical) {
        (71, _) => Medium::Wifi,
        (6, UNSPECIFIED | ETHERNET) => Medium::Wired,
        _ => Medium::Other,
    }
}

fn six(bytes: &[u8], length: u32) -> Option<[u8; 6]> {
    (length == 6).then(|| bytes[..6].try_into().unwrap())
}

/// An IPv4 or IPv6 address, IPv4-mapped ones canonical.
///
/// # Safety
/// `address.lpSockaddr` is null or points to `iSockaddrLength` readable bytes.
unsafe fn socket_address(
    address: &windows::Win32::Networking::WinSock::SOCKET_ADDRESS,
) -> Option<IpAddr> {
    use windows::Win32::Networking::WinSock::*;
    if address.lpSockaddr.is_null() || address.iSockaddrLength < size_of::<ADDRESS_FAMILY>() as i32
    {
        return None;
    }
    let length = address.iSockaddrLength as usize;
    // SAFETY: `lpSockaddr` is non-null and readable for `length >= size_of::<ADDRESS_FAMILY>()`
    // bytes; `SOCKADDR` begins with `sa_family: ADDRESS_FAMILY`.
    let family = unsafe { address.lpSockaddr.cast::<ADDRESS_FAMILY>().read_unaligned() };
    match family {
        AF_INET if length >= size_of::<SOCKADDR_IN>() => {
            // SAFETY: The caller's length covers a SOCKADDR_IN; `read_unaligned` handles 2-byte
            // `SOCKADDR` alignment without UB.
            let value = unsafe { address.lpSockaddr.cast::<SOCKADDR_IN>().read_unaligned() };
            // SAFETY: Every view of the IN_ADDR union is the same four bytes.
            Some(Ipv4Addr::from(unsafe { value.sin_addr.S_un.S_addr }.to_ne_bytes()).into())
        }
        AF_INET6 if length >= size_of::<SOCKADDR_IN6>() => {
            // SAFETY: The caller's length covers a SOCKADDR_IN6; `read_unaligned` handles 2-byte
            // `SOCKADDR` alignment without UB.
            let value = unsafe { address.lpSockaddr.cast::<SOCKADDR_IN6>().read_unaligned() };
            // SAFETY: Every view of the IN6_ADDR union is the same sixteen bytes.
            Some(IpAddr::from(unsafe { value.sin6_addr.u.Byte }).to_canonical())
        }
        _ => None,
    }
}

/// The PC's own address on its default route: the source Windows picks toward
/// a public IPv4 address, or toward a public IPv6 one on an IPv6-only
/// network. Nothing is sent. `None` without a default route.
pub fn default_route_source() -> Result<Option<IpAddr>> {
    // Any public addresses; the route lookup only reads the routing table.
    const PUBLIC_V4: Ipv4Addr = Ipv4Addr::new(8, 8, 8, 8);
    const PUBLIC_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
    match route_source(PUBLIC_V4.into()) {
        Ok(None) => route_source(PUBLIC_V6.into()),
        Ok(source) => Ok(source),
        // An IPv6 route still names the adapter; otherwise the IPv4 error stands.
        Err(error) => match route_source(PUBLIC_V6.into()) {
            Ok(Some(source)) => Ok(Some(source)),
            _ => Err(error),
        },
    }
}

/// The source address of the best route toward `destination`; `None` when
/// none leads there.
fn route_source(destination: IpAddr) -> Result<Option<IpAddr>> {
    use windows::Win32::{
        Foundation::{ERROR_NETWORK_UNREACHABLE, ERROR_NOT_FOUND, ERROR_SUCCESS},
        NetworkManagement::IpHelper::{GetBestRoute2, MIB_IPFORWARD_ROW2},
        Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_INET},
    };
    let mut target = SOCKADDR_INET::default();
    match destination {
        IpAddr::V4(v4) => {
            target.si_family = AF_INET;
            // The IPv4 view of a zeroed union whose family says IPv4.
            target.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(v4.octets());
        }
        IpAddr::V6(v6) => {
            target.si_family = AF_INET6;
            target.Ipv6.sin6_addr.u.Byte = v6.octets();
        }
    }
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    // SAFETY: Every pointer is to a local that outlives the call.
    let status = unsafe { GetBestRoute2(None, 0, None, &target, 0, &mut route, &mut source) };
    if status == ERROR_NETWORK_UNREACHABLE || status == ERROR_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(status.0 as i32))
            .with_context(|| format!("GetBestRoute2 toward {destination}"));
    }
    // SAFETY: The family field is shared by every view; a view is read only
    // when the family names it.
    let address = unsafe {
        match source.si_family {
            AF_INET => Some(IpAddr::from(source.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes())),
            AF_INET6 => Some(IpAddr::from(source.Ipv6.sin6_addr.u.Byte).to_canonical()),
            _ => None,
        }
    };
    Ok(address.filter(|address| !address.is_unspecified()))
}

/// Whether each adapter, by GUID, was last read with wake on magic packet
/// armed; the MAC policy prefers an armed NIC.
static ARMED: RwLock<Option<HashMap<String, bool>>> = RwLock::new(None);

/// The cached readiness of `adapter`; `None` until [`read_nics`] has read it.
pub fn armed(adapter: &Adapter) -> Option<bool> {
    ARMED
        .read()
        .unwrap()
        .as_ref()?
        .get(&adapter.guid.to_ascii_uppercase())
        .copied()
}

/// Remember which adapters [`read_nics`] last read as armed.
pub fn remember_armed(armed: impl IntoIterator<Item = (String, bool)>) {
    *ARMED.write().unwrap() = Some(
        armed
            .into_iter()
            .map(|(guid, armed)| (guid.to_ascii_uppercase(), armed))
            .collect(),
    );
}

/// How long reading the NIC wake settings may take.
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// How long applying them may take before the caller stops waiting.
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(180);
/// The time left for an adapter restart, which takes a few seconds: `apply`
/// starts none later than this before its deadline, so a process that ends
/// when it gives up on a late apply never ends it between disabling and
/// enabling an adapter. A later one waits for the next restart of the PC.
const RESTART_ALLOWANCE: Duration = Duration::from_secs(60);
/// How long `butterpollo.exe --apply-wake-settings` may take: a read and an
/// apply, each bounded above, and some slack. Whoever starts it waits at
/// least this long, so it is never killed before its own deadlines.
pub const SETTINGS_TIMEOUT: Duration =
    Duration::from_secs(READ_TIMEOUT.as_secs() + APPLY_TIMEOUT.as_secs() + 20);

/// The wake settings of every physical adapter, also remembering which are
/// armed. The error says what failed, such as WMI refusing access.
pub fn read_nics() -> Result<NicReport> {
    let report = crate::wmi::on_com_thread("reading the NIC wake settings", READ_TIMEOUT, || {
        nics::read(&mut nics::Native::default())
    })?;
    remember_armed(
        report
            .adapters
            .iter()
            .map(|nic| (nic.guid.clone(), nic.armed())),
    );
    Ok(report)
}

/// Carries out `plan`: changed adapters restart, which drops the network for
/// a few seconds.
pub fn apply_nics(plan: &FixPlan) -> Result<ApplyReport> {
    let restart_before = APPLY_TIMEOUT.saturating_sub(RESTART_ALLOWANCE);
    let plan = plan.clone();
    crate::wmi::on_com_thread("changing the NIC wake settings", APPLY_TIMEOUT, move || {
        nics::apply(&mut nics::Native::default(), &plan, restart_before)
    })
}

/// Run `command` with `input` on its stdin; its exit status, stdout and
/// stderr. It is killed if it hasn't finished within `timeout`; its own
/// children are not.
pub fn output_within(
    command: &mut std::process::Command,
    input: &[u8],
    timeout: Duration,
) -> Result<(std::process::ExitStatus, String, String)> {
    use std::{
        io::{Read, Write},
        process::Stdio,
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", command.get_program().to_string_lossy()))?;
    let read = |stream: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        rx
    };
    let stdout = read(child.stdout.take().map(|s| Box::new(s) as _));
    let stderr = read(child.stderr.take().map(|s| Box::new(s) as _));
    let deadline = Instant::now() + timeout;
    let stdin = child.stdin.take().context("the child has no stdin")?;
    let input = input.to_vec();
    let (write_tx, write_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut stdin = stdin;
        let _ = write_tx.send(stdin.write_all(&input));
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("did not finish within {timeout:?} and was stopped");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let wait_left = Duration::from_secs(1);
    let stdout = stdout.recv_timeout(wait_left).unwrap_or_default();
    let stderr = stderr.recv_timeout(wait_left).unwrap_or_default();
    let write_result = write_rx.recv_timeout(wait_left).unwrap_or_else(|_| {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out writing stdin",
        ))
    });
    match write_result {
        Ok(()) => {}
        // If the child exited non-zero before draining stdin (e.g. PowerShell syntax or
        // invocation error), preserve its exit status and stderr rather than masking them
        // behind a stdin BrokenPipe error.
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe && !status.success() => {}
        Err(error) => return Err(error).context("writing the child's input"),
    }
    Ok((status, stdout, stderr))
}

/// `GetPwrCapabilities` and `HiberbootEnabled`.
pub fn system_facts() -> Result<SystemFacts> {
    use windows::Win32::System::{
        Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES},
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW},
    };
    let mut capabilities = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: `capabilities` is a local the call fills.
    if !unsafe { GetPwrCapabilities(&mut capabilities) } {
        return Err(anyhow::Error::from(windows::core::Error::from_thread())
            .context("reading the power capabilities"));
    }
    let mut value = 0u32;
    let mut size = 4u32;
    // SAFETY: `value` and `size` are locals; RRF_RT_REG_DWORD writes at most 4 bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::w!("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power"),
            windows::core::w!("HiberbootEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    let hiberboot = match status {
        windows::Win32::Foundation::ERROR_SUCCESS => Some(value != 0),
        windows::Win32::Foundation::ERROR_FILE_NOT_FOUND => None,
        error => {
            return Err(std::io::Error::from_raw_os_error(error.0 as i32))
                .context("reading HiberbootEnabled");
        }
    };
    Ok(SystemFacts {
        s3: capabilities.SystemS3,
        modern_standby: capabilities.AoAc,
        hibernate: capabilities.HiberFilePresent,
        hiberboot,
    })
}

/// `CallNtPowerInformation(SystemExecutionState)`: the `ES_*` flags every
/// process's `SetThreadExecutionState` and power requests add up to.
pub fn execution_state() -> Result<u32> {
    use windows::Win32::System::Power::{CallNtPowerInformation, SystemExecutionState};
    let mut state = 0u32;
    // SAFETY: The output buffer is the local `state`, four bytes long.
    unsafe {
        CallNtPowerInformation(
            SystemExecutionState,
            None,
            0,
            Some((&raw mut state).cast()),
            4,
        )
    }
    .ok()
    .context("reading the system execution state")?;
    Ok(state)
}

/// Milliseconds the PC has slept since it started: `GetTickCount64` counts
/// sleep, `QueryUnbiasedInterruptTime` doesn't.
pub fn slept_ms() -> Result<u64> {
    use windows::Win32::System::{
        SystemInformation::GetTickCount64, WindowsProgramming::QueryUnbiasedInterruptTime,
    };
    let mut unbiased = 0u64;
    // SAFETY: Both read clocks; `unbiased` is a local.
    let (ticks, read) = unsafe {
        let ticks = GetTickCount64();
        (ticks, QueryUnbiasedInterruptTime(&mut unbiased).as_bool())
    };
    anyhow::ensure!(read, "QueryUnbiasedInterruptTime failed");
    Ok(ticks.saturating_sub(unbiased / 10_000))
}

/// Seconds since the last input in this session, for `--idle-seconds`:
/// `GetTickCount() - LASTINPUTINFO.dwTime`, wrapping, capped at a week.
pub fn idle_seconds() -> Result<u32> {
    use windows::Win32::{
        System::SystemInformation::GetTickCount,
        UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
    };
    let mut input = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `input` is a local with its size set.
    if !unsafe { GetLastInputInfo(&mut input) }.as_bool() {
        return Err(windows::core::Error::from_thread()).context("reading the last input time");
    }
    // SAFETY: GetTickCount only reads a clock.
    let now = unsafe { GetTickCount() };
    Ok((now.wrapping_sub(input.dwTime) / 1000).min(604_800))
}

/// Set in `--idle-seconds`' exit code when it failed; the low 16 bits carry
/// the Win32 error.
pub const IDLE_FAILED: u32 = 0x8000_0000;
/// Set in `--idle-seconds`' exit code when it read the time; the low 20 bits
/// carry the seconds. Any other code (a panic's 101, a crash) is a failure,
/// never idle time.
pub const IDLE_READ: u32 = 0x4000_0000;

/// `--idle-seconds`' exit code: [`IDLE_READ`] with [`idle_seconds`], or
/// [`IDLE_FAILED`] with the Win32 error (1 when there is none).
pub fn idle_exit_code() -> u32 {
    match idle_seconds() {
        Ok(seconds) => IDLE_READ | seconds,
        Err(error) => {
            IDLE_FAILED
                | error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<windows::core::Error>())
                    .map(|error| error.code().0 as u32 & 0xFFFF)
                    .filter(|&code| code != 0)
                    .unwrap_or(1)
        }
    }
}

/// Enables `SeShutdownPrivilege` on this thread, as Sleep PC does
/// (`power::suspend`), and puts the PC to sleep (S3). Returns after it
/// resumes. The caller has checked for S3 itself.
pub fn suspend() -> Result<()> {
    use windows::Win32::System::Power::SetSuspendState;
    let _privilege = crate::power::shutdown_privilege()?;
    // SAFETY: No pointers; it blocks until the PC resumes.
    if !unsafe { SetSuspendState(false, false, false) } {
        return Err(windows::core::Error::from_thread()).context("SetSuspendState");
    }
    Ok(())
}

/// A `PowerCreateRequest` power request, held until dropped; `powercfg
/// /requests` shows its reason. Windows also ends it when the process exits
/// or crashes, which closes the handle.
pub struct PowerRequest(windows::Win32::Foundation::HANDLE);

// SAFETY: The handle is a kernel object handle, valid on any thread; only
// Drop uses it after creation.
unsafe impl Send for PowerRequest {}

impl PowerRequest {
    /// Keeps the PC from sleeping.
    pub fn system_required(reason: &str) -> Result<Self> {
        use windows::Win32::System::Power::PowerRequestSystemRequired;
        Self::new(reason, &[PowerRequestSystemRequired])
    }
    /// Keeps the console display on, and the PC awake, without input for as
    /// long as it is held, as for a stream: on the lock screen Windows
    /// otherwise switches the display off after a minute, and a display that
    /// is off gives capture no frame. Microsoft pairs the display request
    /// with the system one so the PC cannot sleep under the display.
    pub fn display_required(reason: &str) -> Result<Self> {
        use windows::Win32::System::Power::{
            PowerRequestDisplayRequired, PowerRequestSystemRequired,
        };
        Self::new(
            reason,
            &[PowerRequestSystemRequired, PowerRequestDisplayRequired],
        )
    }
    fn new(
        reason: &str,
        kinds: &[windows::Win32::System::Power::POWER_REQUEST_TYPE],
    ) -> Result<Self> {
        use windows::Win32::System::{
            Power::{PowerCreateRequest, PowerSetRequest},
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        };
        let mut text: Vec<u16> = reason.encode_utf16().chain([0]).collect();
        let context = REASON_CONTEXT {
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: windows::core::PWSTR(text.as_mut_ptr()),
            },
        };
        // SAFETY: `context` and the `text` it points to outlive the call, which copies them.
        let handle = unsafe { PowerCreateRequest(&context) }.context("PowerCreateRequest")?;
        let request = Self(handle);
        for kind in kinds {
            // SAFETY: `handle` is the request just created, closed only by Drop.
            unsafe { PowerSetRequest(handle, *kind) }.context("PowerSetRequest")?;
        }
        Ok(request)
    }
}

impl Drop for PowerRequest {
    fn drop(&mut self) {
        // SAFETY: The handle came from PowerCreateRequest and is closed only here, which also
        // ends the request.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Seconds without input after which a launch wakes the console display.
pub const WAKE_IDLE_SECONDS: u32 = 60;

/// Whether a launch should wake the display: the user has been idle long
/// enough for Windows to switch it off. The display state itself has no
/// readable power value (`GUID_CONSOLE_DISPLAY_STATE` is a notification only),
/// so idle time is the signal; the first-frame watchdog covers the rest.
pub fn should_wake(idle_seconds: u32) -> bool {
    idle_seconds >= WAKE_IDLE_SECONDS
}

/// Wake an off console display with the net-zero mouse move the clients use:
/// a relative +1 then -1, 10 ms apart, on the input desktop. A wrong desktop
/// or a refused SendInput is logged.
pub fn wake_console(reason: &str) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
    };
    let idle = idle_seconds().ok();
    let input = |dx: i32, dy: i32| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let send = |dx: i32, dy: i32| -> Result<()> {
        let input = input(dx, dy);
        // SAFETY: `input` is one initialized INPUT and is copied by SendInput.
        let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        anyhow::ensure!(sent == 1, "Windows refused the display wake input");
        Ok(())
    };
    // The first-frame retry runs on the video session thread, which may own a
    // window (COM, WGC) and cannot attach to the input desktop itself, or would
    // stay there after unlock. `on_input_desktop` runs inline when the thread is
    // already there and otherwise on a fresh scoped thread.
    crate::input::on_input_desktop(|| -> Result<()> {
        send(1, 1)?;
        std::thread::sleep(Duration::from_millis(10));
        send(-1, -1)
    })?;
    tracing::info!(
        reason,
        idle_seconds = ?idle,
        "sent the console display wake with a net-zero mouse move"
    );
    Ok(())
}

/// Wake the console display only when [`should_wake`] says so; logs why.
/// Returns whether a wake was sent.
pub fn wake_console_if_idle(reason: &str) -> bool {
    let idle = idle_seconds().unwrap_or(0);
    if !should_wake(idle) {
        return false;
    }
    tracing::info!(
        reason,
        idle_seconds = idle,
        "the console display may be off; waking it before the stream"
    );
    match wake_console(reason) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(reason, error = %format!("{error:#}"), "could not wake the console display");
            false
        }
    }
}

mod nics;

#[cfg(test)]
mod tests;
