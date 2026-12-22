//! RTSS SDK calls run in a short-lived Rust worker, keeping a stalled third-party
//! message loop outside the streaming process. The profile's unknown fields survive.

use crate::process::{Process, Target};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod pipe;
mod trust;
use pipe::{HelperTimeout, PipeWait, RtssPipe, open_peer_sync};
use trust::{TrustMode, find_plain, load_library_pinned, pin_binary};
pub const KEYS: [&str; 3] = ["Limit", "LimitDenominator", "SyncLimiter"];
const EXECUTABLES: [&str; 2] = ["RTSS.exe", "RTSS64.exe"];
const HOOK_DLLS: [&str; 2] = ["RTSSHooks64.dll", "RTSSHooks.dll"];
const PIPE_PREFIX: &str = r"\\.\pipe\Butterpollo.Rtss.";
/// For fast RTSS SDK/pipe steps; a stalled RTSS must not hold up a stream.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Saving or reloading profiles crosses RTSS's UI message loop and can take >2 s
/// right after a cold elevated RTSS launch (`2118 ms` observed in `SaveProfile`).
const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Starting the helper as SYSTEM in the user's session can take longer.
const STARTUP: Duration = Duration::from_secs(5);

fn step_timeout(step: &str) -> Duration {
    if matches!(step, "SaveProfile" | "UpdateProfiles" | "LoadProfile") {
        SAVE_TIMEOUT
    } else {
        TIMEOUT
    }
}
pub fn root(config: &butterpollo_config::config::Config) -> PathBuf {
    let configured = config.get("rtss_install_path", "");
    let path = PathBuf::from(if configured.is_empty() {
        "RivaTuner Statistics Server"
    } else {
        configured
    });
    if path.is_absolute() {
        return path;
    }
    for name in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = std::env::var_os(name) {
            let candidate = PathBuf::from(base).join(&path);
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    PathBuf::from("C:/Program Files (x86)").join(path)
}
pub fn executable(root: &Path) -> Option<PathBuf> {
    find_plain(root, &EXECUTABLES)
}
fn hooks(root: &Path) -> Option<PathBuf> {
    find_plain(root, &HOOK_DLLS)
}
pub fn available(root: &Path) -> bool {
    executable(root).is_some() && hooks(root).is_some()
}
pub fn running(root: &Path) -> bool {
    use windows::Win32::{
        Foundation::*,
        System::{Diagnostics::ToolHelp::*, Threading::*},
    };
    use windows::core::PWSTR;
    // Configured paths may contain a trailing separator, dot components or a
    // directory junction. Compare the actual directory, not its spelling.
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // SAFETY: `entry` has dwSize set to its size, `size` is the capacity of `path` in UTF-16 units,
    // and the snapshot and each process handle are closed once.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = Process32FirstW(snapshot, &mut entry);
        let mut found = false;
        while next.is_ok() {
            let name = String::from_utf16_lossy(
                &entry.szExeFile[..entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len())],
            );
            if ["RTSS.exe", "RTSS64.exe"]
                .iter()
                .any(|n| name.eq_ignore_ascii_case(n))
                && let Ok(process) = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    entry.th32ProcessID,
                )
            {
                let mut path = vec![0u16; 32768];
                let mut size = path.len() as u32;
                if QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut size,
                )
                .is_ok()
                {
                    let path = PathBuf::from(String::from_utf16_lossy(&path[..size as usize]));
                    found = path.parent().is_some_and(|p| {
                        std::fs::canonicalize(p)
                            .unwrap_or_else(|_| p.to_path_buf())
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&root.to_string_lossy())
                    });
                }
                let _ = CloseHandle(process);
                if found {
                    break;
                }
            }
            next = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
        found
    }
}
pub fn start(root: &Path) -> Result<Option<Process>> {
    let pinned = pin_binary(
        root,
        &EXECUTABLES,
        "RTSS executable is missing",
        TrustMode::AdministratorsOnly,
    )?;
    if running(&pinned.root_path()) {
        return Ok(None);
    }
    let executable = pinned.path().to_path_buf();
    let working_dir = pinned.root_path();
    let process = start_with_elevation(crate::process::is_system(), |elevated| {
        Process::spawn(
            &executable,
            &[],
            Some(&working_dir),
            Target::User { elevated },
            &BTreeMap::new(),
            true,
        )
    })
    .with_context(|| format!("start RTSS at {}", executable.display()))?;
    drop(pinned);
    // RTSSHooks hands profile calls to RTSS's message loop. Until that loop
    // runs they block, as Vibepollo found: a host check's restore to an RTSS
    // started a moment earlier timed out in the helper.
    if !process.wait_input_idle(Duration::from_secs(3)) {
        tracing::warn!("RTSS did not finish starting within 3 s");
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(Some(process))
}
fn start_with_elevation<T>(service: bool, mut spawn: impl FnMut(bool) -> Result<T>) -> Result<T> {
    use windows::{Win32::Foundation::ERROR_ELEVATION_REQUIRED, core::HRESULT};
    match spawn(false) {
        Err(error)
            if error
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|e| e.code() == HRESULT::from_win32(ERROR_ELEVATION_REQUIRED.0)) =>
        {
            if !service {
                return Err(error).context(
                    "RTSS requires administrator privileges. Start RTSS manually as administrator before streaming, or run Rubylight through its installed Windows service",
                );
            }
            // RTSS can require elevation in its manifest or compatibility
            // settings. Use only the signed-in user's linked admin token;
            // RTSS must keep that user's session, profile and desktop.
            tracing::info!("RTSS requires elevation; retrying as the signed-in administrator");
            spawn(true).context(
                "RTSS could not start as the signed-in administrator. Start RTSS manually as administrator before streaming",
            )
        }
        result => result,
    }
}
fn profile_trust_mode() -> TrustMode {
    if crate::process::is_system() {
        TrustMode::AdministratorsOnly
    } else {
        TrustMode::ReparseOnly
    }
}
pub fn read(root: &Path) -> Result<String> {
    trust::read_profile_checked(root, profile_trust_mode())
}
pub fn properties(text: &str) -> Result<BTreeMap<String, Option<u32>>> {
    let mut in_section = false;
    let mut seen = std::collections::BTreeSet::new();
    let mut result: BTreeMap<_, _> = KEYS.iter().map(|k| (k.to_string(), None)).collect();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[Framerate]");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if let Some(key) = KEYS.iter().find(|k| k.eq_ignore_ascii_case(key.trim())) {
            if !seen.insert(*key) {
                bail!("RTSS profile has a duplicate {key}");
            }
            let raw = value.split([';', '#']).next().unwrap_or("").trim();
            if !raw.is_empty() {
                result.insert(key.to_string(), Some(raw.parse()?));
            }
        }
    }
    Ok(result)
}
pub fn replace(text: &str, values: &BTreeMap<String, Option<u32>>) -> Result<String> {
    properties(text)?;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut result = Vec::new();
    let mut in_section = false;
    let mut seen_section = false;
    let mut pending = values.clone();
    let append = |result: &mut Vec<String>, pending: &mut BTreeMap<String, Option<u32>>| {
        for (key, value) in std::mem::take(pending) {
            if let Some(value) = value {
                result.push(format!("{key}={value}"));
            }
        }
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_section {
                append(&mut result, &mut pending);
            }
            in_section = trimmed.eq_ignore_ascii_case("[Framerate]");
            seen_section |= in_section;
        }
        if in_section
            && let Some((key, _)) = trimmed.split_once('=')
            && let Some(key) = values.keys().find(|k| k.eq_ignore_ascii_case(key.trim()))
        {
            if let Some(value) = pending.remove(key).flatten() {
                result.push(format!("{key}={value}"));
            }
            continue;
        }
        result.push(line.into());
    }
    if !seen_section {
        result.push("[Framerate]".into());
    }
    append(&mut result, &mut pending);
    Ok(result.join(newline) + newline)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    root: PathBuf,
    /// Written through the profile SDK and saved before the reload.
    set: BTreeMap<String, u32>,
    /// Only the limiter-disable bit is touched; other RTSS flags are retained.
    disabled: Option<bool>,
    reload: bool,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub flags: u32,
    pub values: BTreeMap<String, Option<u32>>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum Response {
    /// The RTSS call the helper makes next, so a timeout can name it.
    Step {
        step: String,
    },
    Done {
        reply: Reply,
    },
    Error {
        message: String,
    },
}

fn call(request: &Request) -> Result<Reply> {
    // Reject untrusted or reparse-point RTSS roots before spawning the helper.
    let _pinned = pin_binary(
        &request.root,
        &HOOK_DLLS,
        "RTSS hooks missing",
        TrustMode::AdministratorsOnly,
    )?;
    // The user helper cannot write the service's config directory. Keep that
    // directory private and exchange bounded messages over an owned pipe.
    let (pipe, name) = RtssPipe::server(PIPE_PREFIX)?;
    let program = std::env::current_exe()?;
    let worker = Process::spawn(
        &program,
        &[
            "--rtss-worker".into(),
            name.into(),
            "--rtss-parent".into(),
            std::process::id().to_string().into(),
        ],
        program.parent(),
        helper_target(crate::process::is_system(), crate::process::current_session)?,
        &BTreeMap::new(),
        true,
    )
    .context("start RTSS helper in the signed-in user's session")?;
    let started = Instant::now();
    let peer = open_peer_sync(worker.pid);
    if peer.is_none() && worker.exit_code()?.is_some() {
        bail!("RTSS helper exited during starting");
    }
    let mut step = String::from("starting");
    pipe.connect(
        worker.pid,
        &PipeWait {
            started,
            deadline: started + STARTUP,
            step: &step,
            peer: peer.as_ref(),
        },
    )?;
    pipe.send(
        request,
        &PipeWait {
            started,
            deadline: Instant::now() + TIMEOUT,
            step: "sending the request",
            peer: peer.as_ref(),
        },
    )?;
    step = "reading the request".into();
    let mut deadline = Instant::now() + step_timeout(&step);
    let response = loop {
        match pipe.receive::<Response>(&PipeWait {
            started,
            deadline,
            step: &step,
            peer: peer.as_ref(),
        })? {
            Response::Step { step: next } => {
                step = next;
                deadline = Instant::now() + step_timeout(&step);
            }
            response => break response,
        }
    };
    // Let the helper close only after the reply has been read. Closing a named
    // pipe with unread data can discard the result, even on successful exit.
    pipe.send(
        &(),
        &PipeWait {
            started,
            deadline: Instant::now() + TIMEOUT,
            step: "acknowledging reply",
            peer: peer.as_ref(),
        },
    )?;
    ensure!(
        worker.wait(Duration::from_millis(500))? == 0,
        "RTSS helper failed during shutdown"
    );
    match response {
        Response::Done { reply } => Ok(reply),
        Response::Error { message } => bail!("RTSS helper: {message}"),
        Response::Step { .. } => unreachable!("steps are read above"),
    }
}
/// RTSS runs elevated, and Windows drops an unelevated caller's messages to
/// it, so the SDK's UpdateProfiles never reached RTSS: it kept showing and
/// enforcing the old limit. Like Vibepollo, whose SYSTEM host calls the SDK
/// itself, the service runs the helper as SYSTEM in its own (the user's)
/// session. A portable host's helper keeps the host's token.
fn helper_target(service: bool, session: impl FnOnce() -> Result<u32>) -> Result<Target> {
    Ok(if service {
        Target::SystemSession(session()?)
    } else {
        Target::User { elevated: false }
    })
}
pub fn worker(name: &str, parent: u32) -> Result<()> {
    let pipe = RtssPipe::client(name, parent, PIPE_PREFIX)?;
    let started = Instant::now();
    let peer = open_peer_sync(parent);
    let request: Request = pipe.receive(&PipeWait {
        started,
        deadline: started + TIMEOUT,
        step: "reading request",
        peer: peer.as_ref(),
    })?;
    let report = |step: &str| {
        // Progress only; the reply below reports any failure.
        let now = Instant::now();
        let _ = pipe.send(
            &Response::Step { step: step.into() },
            &PipeWait {
                started: now,
                deadline: now + TIMEOUT,
                step,
                peer: peer.as_ref(),
            },
        );
    };
    let response = match execute(&request, &report) {
        Ok(reply) => Response::Done { reply },
        Err(error) => Response::Error {
            message: format!("{error:#}").chars().take(700).collect(),
        },
    };
    let now = Instant::now();
    pipe.send(
        &response,
        &PipeWait {
            started: now,
            deadline: now + TIMEOUT,
            step: "sending reply",
            peer: peer.as_ref(),
        },
    )?;
    let now = Instant::now();
    let _: () = pipe.receive(&PipeWait {
        started: now,
        deadline: now + TIMEOUT,
        step: "awaiting reply acknowledgement",
        peer: peer.as_ref(),
    })?;
    Ok(())
}
/// RTSSHooks' profile and flag calls; tests substitute a simulated RTSS.
trait Sdk {
    /// Reads the Global profile into the SDK's buffer.
    fn load(&self);
    fn set(&self, property: &CStr, value: u32) -> Result<bool>;
    fn save(&self) -> Result<()>;
    /// Asks RTSS to apply its profiles to running applications.
    fn update(&self);
    fn get(&self, property: &CStr) -> Option<u32>;
    fn flags(&self) -> u32;
    fn set_flags(&self, and: u32, xor: u32);
}
struct Hooks {
    load: unsafe extern "C" fn(*const c_char),
    save: Option<unsafe extern "C" fn(*const c_char)>,
    update: unsafe extern "C" fn(),
    flags: unsafe extern "C" fn() -> u32,
    set_flags: unsafe extern "C" fn(u32, u32) -> u32,
    get: unsafe extern "C" fn(*const c_char, *mut u32, u32) -> i32,
    set: Option<unsafe extern "C" fn(*const c_char, *const u32, u32) -> i32>,
    // The function pointers above are valid only while this stays loaded.
    _library: libloading::Library,
}
impl Hooks {
    fn open(root: &Path) -> Result<Self> {
        let pinned = pin_binary(
            root,
            &HOOK_DLLS,
            "RTSS hooks missing",
            TrustMode::AdministratorsOnly,
        )?;
        let library = load_library_pinned(&pinned)?;
        drop(pinned);
        // SAFETY: the symbol types match the RTSSHooks exports, and `_library` keeps every copied
        // function pointer loaded for the lifetime of `Hooks`.
        unsafe {
            Ok(Self {
                load: *library.get(b"LoadProfile\0")?,
                save: library.get(b"SaveProfile\0").ok().map(|f| *f),
                update: *library.get(b"UpdateProfiles\0")?,
                flags: *library.get(b"GetFlags\0")?,
                set_flags: *library.get(b"SetFlags\0")?,
                get: *library.get(b"GetProfileProperty\0")?,
                set: library.get(b"SetProfileProperty\0").ok().map(|f| *f),
                _library: library,
            })
        }
    }
}
// The pointers come from the loaded RTSSHooks exports (see `Hooks::open`).
impl Sdk for Hooks {
    fn load(&self) {
        // SAFETY: the profile name is a NUL-terminated C literal.
        unsafe { (self.load)(c"".as_ptr()) }
    }
    fn set(&self, property: &CStr, value: u32) -> Result<bool> {
        let set = self.set.context("this RTSS has no SetProfileProperty")?;
        // SAFETY: the name is NUL-terminated and `value` is readable for the 4 bytes passed.
        Ok(unsafe { set(property.as_ptr(), &value, 4) } != 0)
    }
    fn save(&self) -> Result<()> {
        let save = self.save.context("this RTSS has no SaveProfile")?;
        // SAFETY: the profile name is a NUL-terminated C literal.
        unsafe { save(c"".as_ptr()) };
        Ok(())
    }
    fn update(&self) {
        // SAFETY: UpdateProfiles takes no arguments.
        unsafe { (self.update)() }
    }
    fn get(&self, property: &CStr) -> Option<u32> {
        let mut value = 0;
        // SAFETY: the name is NUL-terminated and `value` is writable for the 4 bytes passed.
        (unsafe { (self.get)(property.as_ptr(), &mut value, 4) } != 0).then_some(value)
    }
    fn flags(&self) -> u32 {
        // SAFETY: GetFlags takes no arguments.
        unsafe { (self.flags)() }
    }
    fn set_flags(&self, and: u32, xor: u32) {
        // SAFETY: SetFlags takes two masks by value.
        unsafe { (self.set_flags)(and, xor) };
    }
}
fn execute(request: &Request, report: &dyn Fn(&str)) -> Result<Reply> {
    report("loading RTSSHooks");
    let sdk = Hooks::open(&request.root)?;
    run(request, &Reporting { sdk, report })
}
/// Names each RTSS call to the service before making it.
struct Reporting<'a, S> {
    sdk: S,
    report: &'a dyn Fn(&str),
}
impl<S: Sdk> Sdk for Reporting<'_, S> {
    fn load(&self) {
        (self.report)("LoadProfile");
        self.sdk.load()
    }
    fn set(&self, property: &CStr, value: u32) -> Result<bool> {
        (self.report)(&format!(
            "SetProfileProperty {}",
            property.to_string_lossy()
        ));
        self.sdk.set(property, value)
    }
    fn save(&self) -> Result<()> {
        (self.report)("SaveProfile");
        self.sdk.save()
    }
    fn update(&self) {
        (self.report)("UpdateProfiles");
        self.sdk.update()
    }
    fn get(&self, property: &CStr) -> Option<u32> {
        (self.report)(&format!(
            "GetProfileProperty {}",
            property.to_string_lossy()
        ));
        self.sdk.get(property)
    }
    fn flags(&self) -> u32 {
        (self.report)("GetFlags");
        self.sdk.flags()
    }
    fn set_flags(&self, and: u32, xor: u32) {
        (self.report)("SetFlags");
        self.sdk.set_flags(and, xor)
    }
}
/// The order matches Vibepollo, which reaches RTSS 7.3.7: properties, save,
/// UpdateProfiles, then the limiter flag and one more load and update.
fn run(request: &Request, sdk: &impl Sdk) -> Result<Reply> {
    sdk.load();
    if !request.set.is_empty() {
        for (key, value) in &request.set {
            let property = property(key).context("unknown RTSS property")?;
            ensure!(sdk.set(property, *value)?, "RTSS rejected {key}={value}");
        }
        sdk.save()?;
        sdk.update();
    }
    if let Some(disabled) = request.disabled {
        sdk.set_flags(!4, if disabled { 4 } else { 0 });
    }
    if request.reload {
        sdk.load();
        sdk.update();
    }
    Ok(Reply {
        flags: sdk.flags(),
        values: KEYS
            .into_iter()
            .zip(PROPERTIES)
            .map(|(key, property)| (key.into(), sdk.get(property)))
            .collect(),
    })
}
const PROPERTIES: [&CStr; 3] = [
    c"FramerateLimit",
    c"FramerateLimitDenominator",
    c"SyncLimiter",
];
fn property(key: &str) -> Option<&'static CStr> {
    KEYS.iter().position(|k| *k == key).map(|i| PROPERTIES[i])
}
/// RTSS's value for a key its profile leaves out.
fn default_value(key: &str) -> u32 {
    u32::from(key == "LimitDenominator")
}
/// Whether two `(Limit, LimitDenominator)` pairs represent the same RTSS cap:
/// `Limit = 0` is uncapped for any denominator, `LimitDenominator = 0` acts as `1`,
/// and equivalent fractions (e.g. `2997/25` and `11988/100`) match.
pub(crate) fn equivalent_cap(
    have_limit: u32,
    have_denominator: u32,
    want_limit: u32,
    want_denominator: u32,
) -> bool {
    let have_by = u64::from(have_denominator.max(1));
    let want_by = u64::from(want_denominator.max(1));
    (have_limit == 0 && want_limit == 0)
        || u64::from(have_limit) * want_by == u64::from(want_limit) * have_by
}
/// Whether `path` points to a local disk path (without touching UNC shares or devices).
pub(crate) fn is_local_path(path: &Path) -> bool {
    !trust::has_non_disk_prefix(path) && trust::disk_drive_letter(path).is_some()
}
/// RTSS.exe's file version: major, minor, build, revision, cached by executable path and
/// file stamp so status polls don't re-read binary resources unchanged on disk.
pub fn version(root: &Path) -> Option<[u16; 4]> {
    use windows::{
        Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
        },
        core::{HSTRING, w},
    };
    type CachedVersion = (
        PathBuf,
        Option<(u64, std::time::SystemTime)>,
        Option<[u16; 4]>,
    );
    static CACHE: std::sync::Mutex<Option<CachedVersion>> = std::sync::Mutex::new(None);
    let exe = executable(root)?;
    let stamp = std::fs::symlink_metadata(&exe)
        .ok()
        .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
    if stamp.is_some()
        && let Some((cached_exe, cached_stamp, cached_version)) = CACHE.lock().unwrap().as_ref()
        && *cached_exe == exe
        && *cached_stamp == stamp
    {
        return *cached_version;
    }
    let path = HSTRING::from(exe.as_os_str());
    // SAFETY: `data` has the size Windows reported, VerQueryValueW returns a pointer into it
    // with the length checked here, and the structure is read unaligned before `data` drops.
    let version = unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            None
        } else {
            let mut data = vec![0u8; size as usize];
            if GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).is_err() {
                None
            } else {
                let mut info = std::ptr::null_mut();
                let mut length = 0;
                if !VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut info, &mut length).as_bool()
                    || info.is_null()
                    || (length as usize) < size_of::<VS_FIXEDFILEINFO>()
                {
                    None
                } else {
                    let info = std::ptr::read_unaligned(info.cast::<VS_FIXEDFILEINFO>());
                    Some([
                        (info.dwFileVersionMS >> 16) as u16,
                        info.dwFileVersionMS as u16,
                        (info.dwFileVersionLS >> 16) as u16,
                        info.dwFileVersionLS as u16,
                    ])
                }
            }
        }
    };
    if stamp.is_some() {
        *CACHE.lock().unwrap() = Some((exe, stamp, version));
    }
    version
}
/// RTSS 7.3.7 keeps running the Global profile it has open: UpdateProfiles
/// after a direct file edit leaves the live limit unchanged (Vibepollo #378,
/// #479), so the values must go through its profile SDK. That release's
/// RTSS.exe still says 7.3.5.28314. Older RTSS reloads the file, and its SDK
/// mishandles fractional limits.
pub fn profile_sdk(version: Option<[u16; 4]>) -> bool {
    version.is_some_and(|v| v == [7, 3, 5, 28314] || (v[0], v[1], v[2]) >= (7, 3, 7))
}
pub fn query(root: &Path) -> Result<Reply> {
    call(&Request {
        root: root.into(),
        set: BTreeMap::new(),
        disabled: None,
        reload: false,
    })
}
pub fn probe_ready(root: &Path) -> Result<Reply> {
    call(&Request {
        root: root.into(),
        set: BTreeMap::new(),
        disabled: None,
        reload: true,
    })
}
pub fn write_profile(root: &Path, values: &BTreeMap<String, Option<u32>>) -> Result<()> {
    trust::write_profile_checked(root, values, profile_trust_mode())
}
/// Called only after the limiter has durably saved its originals. The service
/// writes the protected profile, so it holds the values even if RTSS stalls;
/// the helper then gives RTSS 7.3.7 the same values through its SDK, reloads
/// and verifies. Older SDK setters reject some rational numerators.
pub fn apply(
    root: &Path,
    values: &BTreeMap<String, Option<u32>>,
    disabled: Option<bool>,
) -> Result<Reply> {
    apply_with_retry_delay(
        root,
        values,
        disabled,
        profile_sdk(version(root)),
        Duration::from_millis(150),
        call,
    )
}
#[cfg(test)]
fn apply_with(
    root: &Path,
    values: &BTreeMap<String, Option<u32>>,
    disabled: Option<bool>,
    sdk: bool,
    call: impl FnMut(&Request) -> Result<Reply>,
) -> Result<Reply> {
    apply_with_retry_delay(root, values, disabled, sdk, Duration::ZERO, call)
}
fn apply_with_retry_delay(
    root: &Path,
    values: &BTreeMap<String, Option<u32>>,
    disabled: Option<bool>,
    sdk: bool,
    retry_delay: Duration,
    mut call: impl FnMut(&Request) -> Result<Reply>,
) -> Result<Reply> {
    ensure!(
        values.keys().all(|key| KEYS.contains(&key.as_str())),
        "unknown RTSS property"
    );
    if !values.is_empty() {
        write_profile(root, values).context("write RTSS Global profile")?;
    }
    // The SDK cannot remove a key; an originally absent one gets RTSS's default.
    let set: BTreeMap<_, _> = if sdk {
        values
            .iter()
            .map(|(key, value)| (key.clone(), value.unwrap_or_else(|| default_value(key))))
            .collect()
    } else {
        BTreeMap::new()
    };
    let request = Request {
        root: root.into(),
        set: set.clone(),
        disabled,
        reload: true,
    };
    let reply = match call(&request) {
        Ok(reply) => reply,
        Err(error) if error.downcast_ref::<HelperTimeout>().is_some() => {
            tracing::warn!(
                root = %root.display(),
                error = %format!("{error:#}"),
                "RTSS helper timed out; retrying once"
            );
            if !retry_delay.is_zero() {
                std::thread::sleep(retry_delay);
            }
            call(&request)?
        }
        Err(error) => return Err(error),
    };
    // SaveProfile rewrote the file that restoration and crash recovery read.
    let saved = properties(&read(root)?)?;
    let saved_value = |key: &str| {
        saved
            .get(key)
            .copied()
            .flatten()
            .unwrap_or_else(|| default_value(key))
    };
    let same_cap = || {
        let have_limit = saved_value("Limit");
        let have_denominator = saved_value("LimitDenominator");
        let want_limit = set.get("Limit").copied().unwrap_or(have_limit);
        let want_denominator = set
            .get("LimitDenominator")
            .copied()
            .unwrap_or(have_denominator);
        equivalent_cap(have_limit, have_denominator, want_limit, want_denominator)
    };
    for (key, value) in &set {
        let actual = saved_value(key);
        ensure!(
            actual == *value
                || (matches!(key.as_str(), "Limit" | "LimitDenominator") && same_cap()),
            "RTSS saved a different {key} than the requested {value}"
        );
    }
    Ok(reply)
}
pub fn wait_ready(root: &Path) -> Result<Reply> {
    wait_ready_with(STARTUP, Duration::from_millis(100), || probe_ready(root))
}
fn wait_ready_with(
    timeout: Duration,
    poll: Duration,
    mut probe: impl FnMut() -> Result<Reply>,
) -> Result<Reply> {
    let deadline = Instant::now() + timeout;
    loop {
        match probe() {
            Ok(reply) => return Ok(reply),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => {
                if !poll.is_zero() {
                    std::thread::sleep(poll);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests;
