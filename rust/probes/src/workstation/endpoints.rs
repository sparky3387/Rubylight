//! Read-only per-session display, audio endpoint, and desktop evidence for the
//! workstation probe. Windows identifiers and friendly names stay in memory;
//! only device metadata, status codes and SHA-256 digests are returned.

#[path = "endpoints/interval.rs"]
mod interval;
#[path = "endpoints/meters.rs"]
mod meters;
#[path = "endpoints/sessions.rs"]
mod sessions;
#[path = "endpoints/volume.rs"]
mod volume;
pub(super) use meters::Meters;

use super::{
    compare::endpoint_digest,
    console_audio::{AudioChanges, AudioStage, Snapshot},
};
use anyhow::Result;
use butterpollo_win_io::audio_route::notify::{EndpointWatch, Wake};
use butterpollo_win_io::audio_route::workstation::{
    ChildPlaybackPin, PlaybackCandidate, PropertyChanges,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{ffi::c_void, mem::size_of};
use windows::{
    Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
            DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
            QueryDisplayConfig,
        },
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_FOUND, ERROR_SUCCESS, HANDLE},
        Media::Audio::{
            DEVICE_STATE_ACTIVE, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
            eCommunications, eConsole, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize,
            },
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetProcessWindowStation,
                GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, UOI_IO,
                UOI_NAME,
            },
            Threading::GetCurrentThreadId,
        },
    },
    core::{HRESULT, PWSTR},
};

const PATH_LIMIT: u32 = 16_384;
const MODE_LIMIT: u32 = 32_768;
const MAX_NAME_UTF16: usize = 32_768;

/// Initializes COM for this call when needed and balances only its own request.
/// An apartment already initialized with another mode is left as it is.
struct ComGuard {
    owned: bool,
}

impl ComGuard {
    fn acquire() -> std::result::Result<Self, windows::core::Error> {
        // SAFETY: CoInitializeEx takes no pointers here. The guard records whether
        // this call must be balanced by CoUninitialize on drop.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            Ok(Self { owned: false })
        } else if hr.is_ok() {
            Ok(Self { owned: true })
        } else {
            Err(hr.into())
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: `owned` is only set after CoInitializeEx returned S_OK or S_FALSE.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owns a string allocated by COM and frees it on every return path.
struct CoTaskWide {
    value: PWSTR,
}

impl CoTaskWide {
    fn new(value: PWSTR) -> Self {
        Self { value }
    }

    /// Copy a bounded COM identifier without lossy replacement of invalid UTF-16.
    fn identifier(&self) -> Option<String> {
        if self.value.is_null() {
            return None;
        }
        let mut units = Vec::new();
        for index in 0..MAX_NAME_UTF16 {
            // SAFETY: `value` is a live NUL-terminated COM allocation, and
            // `index` stays within the explicit bound above.
            let unit = unsafe { *self.value.0.add(index) };
            if unit == 0 {
                return String::from_utf16(&units)
                    .ok()
                    .filter(|id| !id.trim().is_empty());
            }
            units.push(unit);
        }
        None
    }
}

impl Drop for CoTaskWide {
    fn drop(&mut self) {
        if !self.value.is_null() {
            // SAFETY: The COM getter returned this CoTaskMemAlloc pointer and the bytes are
            // no longer read after the drop.
            unsafe { CoTaskMemFree(Some(self.value.0.cast::<c_void>())) };
        }
    }
}

struct OwnedDesktop(HDESK);

impl Drop for OwnedDesktop {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by OpenInputDesktop and is closed once.
        unsafe {
            let _ = CloseDesktop(self.0);
        }
    }
}

fn digest_label(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        hex::encode(butterpollo_crypto::crypto::hash(bytes))
    )
}

fn digest_utf16_slice(units: &[u16]) -> Option<String> {
    let end = units.iter().position(|unit| *unit == 0)?;
    if end == 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(end * 2);
    for unit in &units[..end] {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    Some(digest_label(&bytes))
}

fn user_object_name(handle: HANDLE) -> Option<String> {
    let mut buffer = [0u16; 256];
    // SAFETY: The borrowed handle is live and the writable buffer is passed with
    // its exact byte length.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            size_of::<[u16; 256]>() as u32,
            None,
        )
    }
    .ok()?;
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// A disconnected session can still return a desktop from OpenInputDesktop.
/// Check the calling thread's actual desktop in addition to its name and WTS.
pub(super) fn receives_input() -> Option<bool> {
    let mut flag = windows::core::BOOL(0);
    // SAFETY: this thread owns its borrowed desktop. UOI_IO writes one BOOL.
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId()).ok()?;
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_IO,
            Some((&raw mut flag).cast()),
            size_of::<windows::core::BOOL>() as u32,
            None,
        )
        .ok()?;
    }
    Some(flag.as_bool())
}

fn desktop_evidence() -> Value {
    // SAFETY: GetProcessWindowStation returns a borrowed handle for this process.
    let station = unsafe { GetProcessWindowStation() }.ok();
    let station_interactive = station
        .and_then(|handle| {
            // SAFETY: The handle is borrowed from this process and remains live.
            user_object_name(HANDLE(handle.0))
        })
        .is_some_and(|name| name.eq_ignore_ascii_case("WinSta0"));

    // SAFETY: GetCurrentThreadId has no preconditions and GetThreadDesktop returns
    // a borrowed handle for this thread.
    let thread_desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok();
    let thread_name = thread_desktop.and_then(|handle| {
        // SAFETY: The handle is borrowed from this thread and remains live.
        user_object_name(HANDLE(handle.0))
    });
    let thread_desktop_default = thread_name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case("Default"));

    // SAFETY: The opened input desktop is owned by the guard and the access mask
    // only permits reading its object name.
    let input = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) };
    let input_error = input.as_ref().err().map(|error| error.code().0);
    let input_name = input.ok().and_then(|desktop| {
        let owned = OwnedDesktop(desktop);
        // SAFETY: The desktop handle is live while owned and read only for its name.
        user_object_name(HANDLE((owned.0).0))
    });
    let input_desktop_available = input_name.is_some();
    let input_desktop_default = input_name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case("Default"));
    let thread_on_input_desktop = match (thread_name.as_deref(), input_name.as_deref()) {
        (Some(thread), Some(input)) => thread.eq_ignore_ascii_case(input),
        _ => false,
    };

    json!({
        "window_station_interactive": station_interactive,
        "thread_desktop_default": thread_desktop_default,
        "input_desktop_available": input_desktop_available,
        "open_input_desktop_hresult": input_error,
        "input_desktop_default": input_desktop_default,
        "thread_on_input_desktop": thread_on_input_desktop,
        "receives_input": receives_input(),
    })
}

fn query_display_paths()
-> std::result::Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), u32> {
    for _ in 0..8 {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        // SAFETY: Both counts are live writable references for this call.
        let status = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if status != ERROR_SUCCESS {
            return Err(status.0);
        }
        if path_count > PATH_LIMIT || mode_count > MODE_LIMIT {
            return Err(ERROR_INSUFFICIENT_BUFFER.0);
        }
        if path_count == 0 {
            return Ok((Vec::new(), Vec::new()));
        }
        let mode_capacity = mode_count.max(1);
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_capacity as usize];
        // SAFETY: The initialized buffers match the supplied capacities and stay
        // live through this synchronous read-only query.
        let status = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != ERROR_SUCCESS {
            return Err(status.0);
        }
        paths.truncate((path_count as usize).min(paths.len()));
        modes.truncate((mode_count as usize).min(modes.len()));
        return Ok((paths, modes));
    }
    Err(ERROR_INSUFFICIENT_BUFFER.0)
}

fn source_digest(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: The header type and size match the source-name structure, which is
    // writable for the duration of the call.
    if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
        return None;
    }
    digest_utf16_slice(&source.viewGdiDeviceName)
}

fn target_digest(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: The header type and size match the target-name structure, which is
    // writable for the duration of the call.
    if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0 {
        return None;
    }
    digest_utf16_slice(&target.monitorDevicePath)
}

fn source_size(
    path: &DISPLAYCONFIG_PATH_INFO,
    modes: &[DISPLAYCONFIG_MODE_INFO],
) -> Option<(u32, u32)> {
    // SAFETY: QueryDisplayConfig was called without QDC_VIRTUAL_MODE_AWARE, so
    // modeInfoIdx is the initialized union member.
    let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
    if index == u32::MAX {
        return None;
    }
    let mode = modes.get(index as usize)?;
    if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return None;
    }
    // SAFETY: infoType was checked as SOURCE before reading the sourceMode member.
    let source_mode = unsafe { mode.Anonymous.sourceMode };
    Some((source_mode.width, source_mode.height))
}

/// QueryDisplayConfig requires console access. GDI can also describe a
/// remote display. Its source name is session-relative and cannot establish
/// the identity of a physical monitor or prove that it is isolated.
fn session_displays() -> Vec<Value> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::PCWSTR;
    let mut list = Vec::new();
    for index in 0..128 {
        let mut display = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: cb describes the live output, and a null input enumerates adapters.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut display, 0) }.as_bool() {
            break;
        }
        if (display.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 == 0
            || !display.DeviceName.contains(&0)
        {
            continue;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: the name is NUL terminated. This reads the current mode only.
        let known = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(display.DeviceName.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
        }
        .as_bool();
        list.push(json!({
            "source_digest": digest_utf16_slice(&display.DeviceName),
            "adapter_digest": digest_utf16_slice(&display.DeviceID),
            "width": known.then_some(mode.dmPelsWidth),
            "height": known.then_some(mode.dmPelsHeight),
        }));
    }
    list
}

fn display_evidence() -> Value {
    let (paths, modes) = match query_display_paths() {
        Ok(result) => result,
        Err(error_code) => {
            return json!({
                "status": "error",
                "error_code": error_code,
                "items": [],
            });
        }
    };
    let mut entries = Vec::new();
    for path in paths.iter().filter(|path| {
        // DISPLAYCONFIG_PATH_ACTIVE is not exposed by windows 0.62.
        path.flags & 0x1 != 0
    }) {
        let target_digest = target_digest(path);
        let source_digest = source_digest(path);
        let size = source_size(path, &modes);
        entries.push((
            target_digest,
            source_digest,
            size.map(|(width, _)| width),
            size.map(|(_, height)| height),
        ));
    }
    entries.sort();
    let items = entries
        .into_iter()
        .map(|(target_digest, source_digest, width, height)| {
            json!({
                "target_digest": target_digest,
                "source_digest": source_digest,
                "width": width,
                "height": height,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "status": "ok",
        "items": items,
    })
}

fn endpoint_identity(
    enumerator: &IMMDeviceEnumerator,
    render: bool,
    communications: bool,
) -> Value {
    let flow = if render { eRender } else { eCapture };
    let role = if communications {
        eCommunications
    } else {
        eConsole
    };
    // SAFETY: The enumerator is a live COM interface and returns an owned device
    // interface on success.
    let device: IMMDevice = match unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) } {
        Ok(device) => device,
        Err(error) => {
            if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                return json!({"status": "missing"});
            }
            return json!({"status": "unknown"});
        }
    };
    match device_digest(&device) {
        Some(digest) => json!({"status": "ok", "digest": digest}),
        None => json!({"status": "unknown"}),
    }
}

fn endpoint_id(device: &IMMDevice) -> Option<String> {
    // SAFETY: GetId returns a CoTaskMemAlloc string owned by the guard immediately.
    let id = CoTaskWide::new(unsafe { device.GetId() }.ok()?);
    id.identifier()
}

fn device_digest(device: &IMMDevice) -> Option<String> {
    Some(endpoint_digest(&endpoint_id(device)?))
}

/// A session may have visible devices even when it has no default. Only a
/// complete enumeration can return an empty list. Null means inconclusive.
fn active_devices(
    enumerator: &IMMDeviceEnumerator,
    render: bool,
    pin: Option<&ChildPlaybackPin>,
) -> Option<Vec<String>> {
    let flow = if render { eRender } else { eCapture };
    // SAFETY: The COM apartment and collection live through the bounded
    // enumeration. No streams or device properties are opened.
    unsafe {
        let list = enumerator
            .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
            .ok()?;
        let count = list.GetCount().ok()?;
        if count != 1
            && let Some(pin) = pin
        {
            pin.observe_inventory_render(None);
        }
        if count > 256 {
            return None;
        }
        let mut devices = Vec::with_capacity(count as usize);
        for index in 0..count {
            let id = endpoint_id(&list.Item(index).ok()?)?;
            devices.push(endpoint_digest(&id));
            if count == 1
                && let Some(pin) = pin
            {
                pin.observe_inventory_render(Some(&id));
            }
        }
        devices.sort_unstable();
        Some(devices)
    }
}

fn endpoint_evidence(pin: Option<&ChildPlaybackPin>) -> Value {
    let unknown = || {
        json!({
            "console": {"status": "unknown"},
            "communications": {"status": "unknown"},
            "active_digests": null,
        })
    };
    let guard = match ComGuard::acquire() {
        Ok(guard) => guard,
        Err(_) => {
            return json!({
                "render": unknown(),
                "capture": unknown(),
            });
        }
    };
    // SAFETY: COM is initialized or already active on this thread for the guard's
    // lifetime, and the enumerator is an owned COM interface released before drop.
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(enumerator) => enumerator,
            Err(_) => {
                drop(guard);
                return json!({
                    "render": unknown(),
                    "capture": unknown(),
                });
            }
        };
    let report = json!({
        "render": {
            "console": endpoint_identity(&enumerator, true, false),
            "communications": endpoint_identity(&enumerator, true, true),
            "active_digests": active_devices(&enumerator, true, pin),
        },
        "capture": {
            "console": endpoint_identity(&enumerator, false, false),
            "communications": endpoint_identity(&enumerator, false, true),
            "active_digests": active_devices(&enumerator, false, None),
        },
    });
    drop(enumerator);
    drop(guard);
    report
}

pub(super) fn observe() -> Result<Value> {
    observe_with_playback(None)
}

pub(super) fn observe_with_playback(pin: Option<&ChildPlaybackPin>) -> Result<Value> {
    Ok(json!({
        "desktop": desktop_evidence(),
        "displays": display_evidence(),
        "session_displays": session_displays(),
        "game_controllers": butterpollo_win_io::workstation::controllers::observe(),
        "default_endpoints": endpoint_evidence(pin),
    }))
}

/// Monitor only session metadata, never audio buffers. A console session
/// attributed to this process disqualifies a muted run. Only the dedicated
/// speaker test accepts new provider sessions on its pinned endpoint.
pub(super) struct ConsoleAudio {
    baseline: Snapshot,
    interval: Option<interval::Measurement>,
    levels: Option<volume::VolumeWatch>,
    sessions: sessions::Subscriptions,
    samples: u32,
    exercise: bool,
    startup_events: Option<u8>,
    changed: Arc<AudioChanges>,
    // Unregister notifications before leaving this thread's COM apartment.
    _watch: EndpointWatch,
    _com: ComGuard,
}

pub(super) struct AudioReport {
    pub samples: u32,
    pub watch: &'static str,
    pub route: Option<&'static str>,
    pub properties: Option<PropertyChanges>,
    pub levels: Option<Value>,
}

impl ConsoleAudio {
    pub fn start(mode: super::AudioTest, pin: Option<PlaybackCandidate>) -> Result<Self> {
        anyhow::ensure!(
            matches!(mode, super::AudioTest::Speakers | super::AudioTest::Tone) == pin.is_some(),
            AudioStage("device_identity")
        );
        let mut watch = Self::inventory(pin)?;
        watch.baseline.watch_label(mode)?;
        // Read-only, from before the connection through cleanup. A missing
        // observation must never be treated as proof the controls stayed put.
        if matches!(mode, super::AudioTest::Speakers | super::AudioTest::Tone) {
            let speaker = watch
                .sessions
                .trace
                .as_ref()
                .ok_or(AudioStage("device_identity"))?;
            watch.levels =
                volume::VolumeWatch::acquire(watch.baseline.outputs(), speaker.endpoint()).ok();
        }
        if matches!(
            mode,
            super::AudioTest::MutedInventory | super::AudioTest::ChildSink
        ) {
            // Prove the disconnected control retained both "none" settings
            // while the same subscriptions are live, before any sign-in.
            butterpollo_win_io::workstation::desktop::check_disconnected_silence()?;
        }
        if mode != super::AudioTest::Attributed {
            for _ in 0..4 {
                std::thread::sleep(std::time::Duration::from_millis(250));
                watch.recheck()?;
            }
        }
        if matches!(
            mode,
            super::AudioTest::Speakers | super::AudioTest::Tone | super::AudioTest::ChildSink
        ) {
            watch.exercise = true;
            watch.changed.begin_startup();
        }
        Ok(watch)
    }

    pub fn speakers(&self) -> bool {
        self.exercise
    }

    pub fn finish_startup(&mut self) -> Result<()> {
        self.startup_events = Some(self.changed.finish_startup()?);
        self.recheck()
    }

    pub fn speaker_counts(&self) -> Option<(u8, usize, u32)> {
        self.sessions
            .trace
            .as_ref()
            .map(|trace| trace.counts(&self.changed))
    }

    pub fn startup_events(&self) -> Option<u8> {
        self.startup_events
    }

    // The connection path always checks its requested scope in start().
    fn inventory(pin: Option<PlaybackCandidate>) -> Result<Self> {
        let com = ComGuard::acquire().map_err(|_| AudioStage("com"))?;
        // A caller on an STA cannot receive the session manager callbacks.
        anyhow::ensure!(com.owned, AudioStage("session_watch_apartment"));
        let changed = Arc::new(AudioChanges::default());
        let signal = |kind| -> Wake {
            let changed = Arc::clone(&changed);
            Arc::new(move || changed.record(kind))
        };
        // Register before the baseline. Even a route change that reverses
        // itself between samples must invalidate the observation.
        let properties = match &pin {
            Some(pin) => pin.silence_property_watch()?,
            None => signal(AudioChanges::PROPERTY_CHANGED).into(),
        };
        let watch = EndpointWatch::diagnostic(
            signal(AudioChanges::ENDPOINT),
            signal(AudioChanges::DEFAULT_CHANGED),
            properties,
        )
        .map_err(|_| AudioStage("watch"))?;
        let mut sessions = sessions::Subscriptions::new(changed.clone(), pin);
        let baseline = sessions::observe(Some(&mut sessions))?;
        anyhow::ensure!(
            sessions.pin.is_some() == sessions.trace.is_some(),
            AudioStage("device_identity")
        );
        // Require two complete observations before the Windows sign-in.
        baseline.recheck(&changed, || sessions::observe(None))?;
        Ok(Self {
            baseline,
            interval: None,
            levels: None,
            sessions,
            samples: 1,
            exercise: false,
            startup_events: None,
            changed,
            _watch: watch,
            _com: com,
        })
    }

    pub fn meters(&self) -> Result<Meters> {
        let target = self
            .sessions
            .trace
            .as_ref()
            .ok_or(AudioStage("meter_device"))?
            .endpoint();
        Meters::start(self.baseline.outputs().clone(), target.to_owned())
    }

    pub fn begin_exercise(&self) -> Result<()> {
        if let Some(pin) = &self.sessions.pin {
            pin.begin_silence_test()?;
        }
        Ok(())
    }

    pub fn recheck(&mut self) -> Result<()> {
        self.check_events()?;
        if let Some(levels) = &mut self.levels {
            levels.sample();
        }
        self.baseline.recheck(&self.changed, || {
            if let Some(pin) = &self.sessions.pin {
                pin.recheck()?;
            }
            self.sessions.attribute_created(&self.baseline)?;
            let mut now = sessions::observe(None)?;
            if let Some(trace) = &mut self.sessions.trace {
                trace.sample(&self.baseline, &mut now)?;
            }
            Ok(now)
        })?;
        self.samples += 1;
        Ok(())
    }

    pub fn check_events(&self) -> Result<()> {
        let error = match self.changed.check() {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        // The callback never queries COM. On the registering thread, report
        // only a bounded classification and keep the original failure latched.
        if self.exercise
            && self.changed.unexpected_creation()
            && let Ok(now) = sessions::observe(None)
            && let Some(reason) = self.baseline.new_session_reason(&now)
        {
            return Err(AudioStage(reason).into());
        }
        Err(error)
    }

    fn finish_inventory(mut self) -> Result<(Snapshot, u32)> {
        self.sessions.close()?;
        self.check_events()?;
        Ok((self.baseline, self.samples))
    }

    pub fn finish(mut self, mode: super::AudioTest) -> Result<AudioReport> {
        let levels = self.levels.take().map(volume::VolumeWatch::finish);
        self.sessions.close()?;
        self.sessions.attribute_created(&self.baseline)?;
        self.check_events()?;
        let properties = if let Some(pin) = &self.sessions.pin {
            pin.recheck()?;
            pin.silence_property_changes()?
        } else {
            None
        };
        let watch = if properties.is_some() {
            super::SPEAKER_PROPERTIES
        } else {
            self.baseline.watch_label(mode)?
        };
        let route = self
            .sessions
            .trace
            .as_ref()
            .map(|trace| trace.result(&self.changed))
            .or((mode == super::AudioTest::ChildSink).then_some("console_playback_disabled"));
        Ok(AudioReport {
            samples: self.samples,
            watch,
            route,
            properties,
            levels,
        })
    }
}

/// Keep readiness separate from authorization. The standalone command runs
/// before a connection, never enables audio and never publishes an endpoint ID.
pub(super) fn check_candidates() -> Value {
    use butterpollo_win_io::audio_route::workstation::{CandidatePin, PlaybackCandidate};
    use butterpollo_win_io::workstation::desktop;
    let mut observer = ConsoleAudio::inventory(None);
    let mut pin = CandidatePin::acquire();
    let mut playback = PlaybackCandidate::acquire();
    // Keep every watch live through both disconnected control checks and
    // verify all three snapshots again before reporting a retained output.
    let silent = desktop::check_disconnected_silence().is_ok();
    let retained = playback
        .as_ref()
        .is_ok_and(|output| desktop::check_disconnected_playback(output).is_ok());
    let mut outcome = if pin.is_ok() {
        "stable_candidates"
    } else {
        "unavailable"
    };
    for _ in 0..4 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Ok(watch) = observer.as_mut()
            && let Err(error) = watch.recheck()
        {
            observer = Err(error);
        }
        if let Ok(pair) = &pin
            && let Err(error) = pair.recheck()
        {
            outcome = "invalidated";
            pin = Err(error);
        }
        if let Ok(output) = &playback
            && let Err(error) = output.recheck()
        {
            playback = Err(error);
        }
    }
    let binding = match &playback {
        Err(_) => "no_candidate",
        Ok(_) if retained => "retained_while_disconnected",
        Ok(_) => "unconfirmed",
    };
    let mut report = super::console_audio::guard_report(
        observer.and_then(ConsoleAudio::finish_inventory),
        silent,
    );
    report["pair"] = json!(outcome);
    report["pair_refusal"] = json!(pin.as_ref().err().map(CandidatePin::refusal));
    report["playback_only_binding"] = json!(binding);
    report["playback_refusal"] = json!(playback.as_ref().err().map(CandidatePin::refusal));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Matched control for the speaker exercise without creating a desktop,
    /// connecting an RDP control, launching a worker or opening an audio stream.
    /// A quiet result cannot establish anything about the child route.
    #[test]
    #[ignore = "requires an idle, interactive Windows console with a dedicated virtual output"]
    fn speaker_watch_without_a_child_or_playback() -> Result<()> {
        use super::super::AudioTest;
        use butterpollo_win_io::workstation::{ProbeLogon, inventory};
        use std::{thread::sleep, time::Duration};

        let console = || -> Result<ProbeLogon> {
            let now = inventory()?;
            anyhow::ensure!(
                now.console_session_id == Some(now.current_session_id)
                    && now.child_session_id.is_none()
                    && (now.child_session_id_known || now.child_sessions_enabled == Some(false))
                    && receives_input() == Some(true),
                "expected the active console without a child"
            );
            ProbeLogon::observe(now.current_session_id)
                .ok_or_else(|| anyhow::anyhow!("unknown console logon"))
        };
        let parent = console()?;
        let output = PlaybackCandidate::for_silence_test()?;
        let mut watch = ConsoleAudio::start(AudioTest::Speakers, Some(output))?;
        for _ in 0..75 {
            anyhow::ensure!(parent.unchanged(), "console changed");
            watch.check_events()?;
            sleep(Duration::from_millis(100));
        }
        watch.finish_startup()?;
        for _ in 0..4 {
            sleep(Duration::from_millis(500));
            watch.recheck()?;
        }
        anyhow::ensure!(console()? == parent, "console changed");
        watch.begin_exercise()?;
        for step in 0..250 {
            sleep(Duration::from_millis(100));
            anyhow::ensure!(parent.unchanged(), "console changed");
            watch.check_events()?;
            if step % 5 == 4 {
                watch.recheck()?;
            }
        }
        anyhow::ensure!(console()? == parent, "console changed");
        anyhow::ensure!(
            watch.speaker_counts() == Some((0, 0, 0)),
            "unexpected playback"
        );
        let report = watch.finish(AudioTest::Speakers)?;
        println!(
            "console_only {}",
            json!({"samples": report.samples, "properties": report.properties})
        );
        anyhow::ensure!(report.properties.is_none(), "endpoint property changed");
        Ok(())
    }

    #[test]
    fn device_labels_are_hashed_only_up_to_the_terminator() {
        let sample = "unit-test device";
        let raw: Vec<u16> = sample.encode_utf16().collect();
        assert_eq!(digest_utf16_slice(&raw), None);
        assert_eq!(digest_utf16_slice(&[0]), None);
        let mut terminated = raw.clone();
        terminated.extend([0, 42]);
        let digest = digest_utf16_slice(&terminated).unwrap();
        let bytes: Vec<_> = raw.iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(digest, digest_label(&bytes));
        assert!(!digest.contains(sample));
    }
}
