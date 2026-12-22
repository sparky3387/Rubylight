//! Read-only pinned display topology for one verified limited child worker.
//!
//! Observation is scoped to the worker's guarded current-child desktop with
//! synchronous `EnumDisplayMonitors`, monitor information, effective DPI, and
//! current GDI/DEVMODE orientation. It never calls `QueryDisplayConfig`, changes
//! display state, reads unrelated processes, logs, or serializes raw monitor
//! identities, device labels, paths, or handles.

use super::super::{WorkerEvidence, WorkerObservation, desktop_receives_input, user_object_name};
use super::{BoundWindow, DisplayEvidence, monitor_display, validate_display};
use anyhow::{Context, Result, ensure};
use butterpollo_session::workstation::presentation::feed::video::{Display, Orientation, Topology};
use sha2::{Digest, Sha256};
use std::{
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, LPARAM, RECT},
        Graphics::Gdi::{
            DEVMODEW, DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, DMDO_90,
            DMDO_180, DMDO_270, DMDO_DEFAULT, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors,
            EnumDisplaySettingsW, HDC, HMONITOR,
        },
        System::{StationsAndDesktops::GetThreadDesktop, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
    },
    core::{BOOL, PCWSTR},
};

const MAX_DISPLAYS: usize = 16;
const DISPLAY_SLOT_DOMAIN: &[u8] = b"rubylight.workstation.child-display-slot.v1\0";

#[derive(Clone, PartialEq, Eq)]
struct MonitorSample {
    display: DisplayEvidence,
    orientation: Orientation,
}

#[derive(Clone, PartialEq, Eq)]
struct DisplaySnapshot {
    monitors: Vec<MonitorSample>,
}

/// Classified result of observing the child desktop during an authorized resize.
/// Only an explicitly verified single-display mode transition may be retried;
/// worker identity, desktop, and multi-display topology errors are always fatal.
pub enum ResizeDesktopObservation {
    Pinned(Box<ChildDisplayPin>),
    TransientGeometryChange,
}

enum ModeSampleError {
    TransientModeTransition,
    Fatal(anyhow::Error),
}

/// Opaque read-only pin of the limited child worker's current display
/// topology. Any failed check permanently retires the pin.
#[derive(PartialEq)]
pub struct ChildDisplayPin {
    worker: WorkerEvidence,
    snapshot: DisplaySnapshot,
    topology: Topology,
    retired: std::cell::Cell<bool>,
}

impl ChildDisplayPin {
    pub fn desktop(worker: &super::WorkerIdentity) -> Result<Self> {
        worker.require_supervised_child()?;
        let snapshot = sample_monitors(worker.window_desktop_name()?)?;
        let topology = snapshot.topology()?;
        let pin = Self {
            worker: worker.evidence.clone(),
            snapshot,
            topology,
            retired: std::cell::Cell::new(false),
        };
        pin.check_desktop(worker)?;
        Ok(pin)
    }

    /// Observe the child desktop during an authorized resize, classifying only
    /// single-display mid-transition GDI/DEVMODE mismatches or geometry updates
    /// on the exact same monitor identity and display slot as
    /// [`ResizeDesktopObservation::TransientGeometryChange`]. Worker identity,
    /// desktop, monitor identity/slot, zero-display, multi-display, or
    /// unclassified mode-query failures always return `Err`.
    pub fn observe_desktop_for_resize(
        worker: &super::WorkerIdentity,
        expected_slot: u64,
    ) -> Result<ResizeDesktopObservation> {
        worker.require_supervised_child()?;
        let expected_desktop = worker.window_desktop_name()?;
        let first = sample_single_monitor_for_resize(expected_desktop, worker, expected_slot)?;

        worker.require_supervised_child()?;
        let second = sample_single_monitor_for_resize(expected_desktop, worker, expected_slot)?;
        match classify_resize_pair(first, second, expected_slot)? {
            ResizePairOutcome::Stable(snapshot, topology) => {
                worker.recheck()?;
                Ok(ResizeDesktopObservation::Pinned(Box::new(Self {
                    worker: worker.evidence.clone(),
                    snapshot,
                    topology,
                    retired: std::cell::Cell::new(false),
                })))
            }
            ResizePairOutcome::TransientGeometryChange => {
                worker.recheck()?;
                Ok(ResizeDesktopObservation::TransientGeometryChange)
            }
        }
    }
    pub fn check_desktop(&self, worker: &super::WorkerIdentity) -> Result<()> {
        ensure!(!self.retired.replace(true) && self.worker == worker.evidence);
        worker.require_supervised_child()?;
        let current = sample_monitors(worker.window_desktop_name()?)?;
        ensure!(self.snapshot.same_desktop(current));
        worker.recheck()?;
        self.retired.set(false);
        Ok(())
    }

    /// Observe the worker's current child desktop twice under the target's
    /// binding checks, then recheck the new pin once. A malformed, incomplete,
    /// ambiguous or changed topology is refused.
    pub fn acquire(target: &BoundWindow) -> Result<Self> {
        target.recheck()?;
        let worker = target.worker.evidence.clone();
        let first = sample_desktop(target)?;
        target.recheck()?;
        let second = sample_desktop(target)?;
        target.recheck()?;
        ensure!(
            first == second,
            "workstation display topology changed during acquisition"
        );
        let topology = second.topology()?;
        let pin = Self {
            worker,
            snapshot: second,
            topology,
            retired: std::cell::Cell::new(false),
        };
        pin.recheck(target)?;
        Ok(pin)
    }

    /// Freshly revalidate the same worker, target window, desktop, and exact
    /// private monitor topology. A failed check retires this pin permanently.
    pub fn recheck(&self, target: &BoundWindow) -> Result<()> {
        ensure!(
            !self.retired.replace(true),
            "workstation display pin retired"
        );
        ensure!(
            target.worker.evidence == self.worker,
            "workstation display owner changed"
        );
        target.recheck()?;
        let fresh = sample_desktop(target)?;
        target.recheck()?;
        ensure!(
            fresh == self.snapshot,
            "workstation display topology changed"
        );
        ensure!(
            fresh.topology()? == self.topology,
            "workstation display topology changed"
        );
        self.retired.set(false);
        Ok(())
    }

    /// The device and HMONITOR never leave this worker. No implicit primary
    /// selection when the topology is ambiguous.
    pub fn monitor(&self, worker: &super::WorkerIdentity) -> Result<(&str, usize, u32)> {
        self.check_desktop(worker)?;
        let [sample] = self.snapshot.monitors.as_slice() else {
            anyhow::bail!("Expected a single child monitor")
        };
        let d = &sample.display;
        Ok((&d.device, d.monitor, d.dpi_x))
    }

    pub fn topology(&self) -> &Topology {
        &self.topology
    }
}

impl DisplaySnapshot {
    fn from_monitors(mut monitors: Vec<MonitorSample>) -> Result<Self> {
        validate_monitors(&monitors)?;
        monitors.sort_unstable_by_key(|sample| display_slot_id(&sample.display.device));
        Ok(Self { monitors })
    }

    /// The shell can settle its taskbar after a DPI change. Both samples
    /// have passed validate_monitors, including containment of rcWork.
    /// A desktop stream uses rcMonitor. Window pins still require the
    /// entire original snapshot, including the work area.
    fn same_desktop(&self, mut current: Self) -> bool {
        if let ([original], [observed]) =
            (self.monitors.as_slice(), current.monitors.as_mut_slice())
        {
            observed.display.work_rect = original.display.work_rect;
        }
        self == &current
    }

    fn displays(&self) -> Result<Vec<Display>> {
        self.monitors
            .iter()
            .map(|sample| {
                let [x, y, _, _] = sample.display.monitor_rect;
                let (width, height) = rect_size(sample.display.monitor_rect)?;
                Ok(Display {
                    id: display_slot_id(&sample.display.device),
                    x,
                    y,
                    width,
                    height,
                    scale_pct: scale_percent(sample.display.dpi_x)?,
                    orientation: sample.orientation,
                    primary: sample.display.flags & MONITORINFOF_PRIMARY != 0,
                })
            })
            .collect()
    }

    fn topology(&self) -> Result<Topology> {
        Topology::new(&self.displays()?)
            .map_err(|_| anyhow::anyhow!("workstation display topology is invalid"))
    }
}

fn validate_monitors(monitors: &[MonitorSample]) -> Result<()> {
    ensure!(
        !monitors.is_empty(),
        "workstation child desktop has no displays"
    );
    ensure!(
        monitors.len() <= MAX_DISPLAYS,
        "workstation display topology exceeds its display limit"
    );
    let mut primaries = 0usize;
    for (index, sample) in monitors.iter().enumerate() {
        validate_display(&sample.display)?;
        let normalized = normalized_device_label(&sample.display.device);
        ensure!(
            !normalized.is_empty(),
            "workstation display name is invalid"
        );
        let (width, height) = rect_size(sample.display.monitor_rect)?;
        ensure!(
            sample.orientation.matches_dimensions(width, height),
            "workstation display orientation does not match its geometry"
        );
        let slot = display_slot_id(&sample.display.device);
        ensure!(slot != 0, "workstation display slot is invalid");
        for other in &monitors[..index] {
            ensure!(
                sample.display.monitor != other.display.monitor,
                "workstation display enumeration is ambiguous"
            );
            ensure!(
                normalized != normalized_device_label(&other.display.device),
                "workstation display names are ambiguous"
            );
            ensure!(
                slot != display_slot_id(&other.display.device),
                "workstation display slots are ambiguous"
            );
        }
        if sample.display.flags & MONITORINFOF_PRIMARY != 0 {
            primaries += 1;
        }
    }
    ensure!(
        primaries == 1,
        "workstation child desktop requires exactly one primary display"
    );
    Ok(())
}

fn validate_target_display(snapshot: &DisplaySnapshot, expected: &DisplayEvidence) -> Result<()> {
    let monitor = snapshot
        .monitors
        .iter()
        .find(|sample| sample.display.monitor == expected.monitor)
        .context("workstation target display is unavailable")?;
    ensure!(
        &monitor.display == expected,
        "workstation target display changed"
    );
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
struct DesktopGuard {
    handle: usize,
    name: String,
    receives_input: bool,
}

fn observe_thread_desktop(expected: &str) -> Result<DesktopGuard> {
    ensure!(
        !expected.is_empty() && !expected.contains('\0'),
        "workstation worker desktop expectation is invalid"
    );
    // SAFETY: GetCurrentThreadId has no preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    // SAFETY: GetThreadDesktop returns a borrowed handle for this live thread
    // and does not change thread or desktop state.
    let desktop = unsafe { GetThreadDesktop(thread_id) }
        .context("workstation worker thread desktop is unavailable")?;
    ensure!(
        !desktop.is_invalid(),
        "workstation worker thread desktop is unavailable"
    );
    let borrowed = HANDLE(desktop.0);
    let name = user_object_name(borrowed)
        .context("workstation worker thread desktop name is unavailable")?;
    let receives_input = desktop_receives_input(borrowed);
    ensure!(
        !name.is_empty() && !name.contains('\0'),
        "workstation worker thread desktop name is invalid"
    );
    ensure!(
        receives_input,
        "workstation worker desktop is not interactive"
    );
    ensure!(
        name.eq_ignore_ascii_case(expected),
        "workstation worker desktop changed"
    );
    Ok(DesktopGuard {
        handle: desktop.0 as usize,
        name,
        receives_input,
    })
}

impl WorkerObservation {
    /// Exercise the private feed's monitor checks and layout encoding without
    /// granting a display pin or disclosing device identities to the probe.
    pub fn display_geometry(&self) -> Result<serde_json::Value> {
        self.recheck()?;
        let desktop = self
            .0
            .desktop
            .thread_desktop
            .as_deref()
            .filter(|name| !name.is_empty())
            .context("workstation worker desktop is unavailable")?;
        let first = sample_monitors(desktop)?;
        self.recheck()?;
        let second = sample_monitors(desktop)?;
        self.recheck()?;
        geometry_report(&first, &second)
    }
}

fn geometry_report(first: &DisplaySnapshot, second: &DisplaySnapshot) -> Result<serde_json::Value> {
    ensure!(first == second, "workstation monitor observation changed");
    let topology = second.topology()?;
    ensure!(
        Topology::decode(&topology.encode()).as_ref() == Some(&topology),
        "workstation monitor layout cannot be reproduced"
    );
    let displays: Vec<_> = topology
        .displays()
        .iter()
        .map(|d| {
            serde_json::json!({
                "width": d.width, "height": d.height, "primary": d.primary,
                "scale_pct": d.scale_pct, "orientation": d.orientation,
            })
        })
        .collect();
    Ok(serde_json::Value::Array(displays))
}

fn sample_desktop(target: &BoundWindow) -> Result<DisplaySnapshot> {
    let snapshot = sample_monitors(target.worker.window_desktop_name()?)?;
    validate_target_display(&snapshot, &target.evidence.display)?;
    Ok(snapshot)
}

fn sample_monitors(expected_desktop: &str) -> Result<DisplaySnapshot> {
    let before = observe_thread_desktop(expected_desktop)?;
    let monitors = enumerate_monitors()?;
    let after = observe_thread_desktop(expected_desktop)?;
    ensure!(
        before.handle == after.handle
            && before.name == after.name
            && before.receives_input == after.receives_input,
        "workstation worker desktop changed during display observation"
    );
    DisplaySnapshot::from_monitors(monitors)
}

#[derive(Default)]
struct MonitorScan {
    monitors: Vec<MonitorSample>,
    failure: Option<&'static str>,
}

impl MonitorScan {
    fn fail(&mut self, message: &'static str) {
        if self.failure.is_none() {
            self.failure = Some(message);
        }
    }

    fn visit(&mut self, monitor: HMONITOR) -> bool {
        if self.failure.is_some() {
            return false;
        }
        if self.monitors.len() >= MAX_DISPLAYS {
            self.fail("workstation display topology exceeds its display limit");
            return false;
        }
        let handle = monitor.0 as usize;
        if handle == 0 || handle == usize::MAX {
            self.fail("workstation display handle is malformed");
            return false;
        }
        if self
            .monitors
            .iter()
            .any(|sample| sample.display.monitor == handle)
        {
            self.fail("workstation display enumeration is ambiguous");
            return false;
        }
        match sample_monitor(monitor) {
            Ok(sample) => {
                self.monitors.push(sample);
                true
            }
            Err(_) => {
                self.fail("workstation display information is unavailable");
                false
            }
        }
    }
}

fn enumerate_monitors() -> Result<Vec<MonitorSample>> {
    let mut scan = MonitorScan::default();
    // SAFETY: `scan` is a live local that outlives this synchronous
    // enumeration; the callback catches panics and only reads monitor state.
    let listed = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(visit_monitor),
            LPARAM((&mut scan as *mut MonitorScan) as isize),
        )
    };
    if let Some(failure) = scan.failure {
        anyhow::bail!("{failure}");
    }
    ensure!(
        listed.as_bool(),
        "cannot enumerate workstation child desktop displays"
    );
    ensure!(
        !scan.monitors.is_empty(),
        "workstation child desktop has no displays"
    );
    Ok(scan.monitors)
}

unsafe extern "system" fn visit_monitor(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: EnumDisplayMonitors passes the live `&mut MonitorScan` from
        // `enumerate_monitors` for this synchronous callback.
        let scan = unsafe { &mut *(lparam.0 as *mut MonitorScan) };
        scan.visit(monitor)
    }));
    match outcome {
        Ok(continue_enumeration) => continue_enumeration.into(),
        Err(_) => {
            // SAFETY: The same live `&mut MonitorScan` remains valid in the
            // catch handler; `fail` only stores a static message.
            let scan = unsafe { &mut *(lparam.0 as *mut MonitorScan) };
            scan.fail("workstation display enumeration panicked");
            false.into()
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct MonitorIdentity {
    monitor: usize,
    device: String,
    flags: u32,
}

impl MonitorIdentity {
    fn from_display(display: &DisplayEvidence) -> Self {
        Self {
            monitor: display.monitor,
            device: normalized_device_label(&display.device),
            flags: display.flags,
        }
    }
}

#[derive(Clone)]
enum ResizeSample {
    Complete(MonitorSample),
    TransientMode(MonitorIdentity),
}

impl ResizeSample {
    fn identity(&self) -> MonitorIdentity {
        match self {
            Self::Complete(sample) => MonitorIdentity::from_display(&sample.display),
            Self::TransientMode(identity) => identity.clone(),
        }
    }
}

enum ResizePairOutcome {
    Stable(DisplaySnapshot, Topology),
    TransientGeometryChange,
}

fn classify_resize_pair(
    first: ResizeSample,
    second: ResizeSample,
    expected_slot: u64,
) -> Result<ResizePairOutcome> {
    let first_id = first.identity();
    let second_id = second.identity();
    ensure!(
        display_slot_id(&first_id.device) == expected_slot
            && display_slot_id(&second_id.device) == expected_slot
            && first_id.flags & MONITORINFOF_PRIMARY != 0
            && second_id.flags & MONITORINFOF_PRIMARY != 0,
        "workstation display slot changed during resize"
    );
    ensure!(
        first_id == second_id,
        "workstation display identity changed during resize"
    );
    match (first, second) {
        (ResizeSample::Complete(first), ResizeSample::Complete(second)) => {
            let first_snapshot = DisplaySnapshot::from_monitors(vec![first])?;
            let topology = first_snapshot.topology()?;
            let second_snapshot = DisplaySnapshot::from_monitors(vec![second])?;
            if second_snapshot == first_snapshot {
                Ok(ResizePairOutcome::Stable(first_snapshot, topology))
            } else {
                Ok(ResizePairOutcome::TransientGeometryChange)
            }
        }
        _ => Ok(ResizePairOutcome::TransientGeometryChange),
    }
}

fn sample_single_monitor_for_resize(
    expected_desktop: &str,
    worker: &super::WorkerIdentity,
    expected_slot: u64,
) -> Result<ResizeSample> {
    let before = observe_thread_desktop(expected_desktop)?;
    let handles = enumerate_monitor_handles()?;
    let after = observe_thread_desktop(expected_desktop)?;
    ensure!(
        before.handle == after.handle
            && before.name == after.name
            && before.receives_input == after.receives_input,
        "workstation worker desktop changed during display observation"
    );
    worker.recheck()?;
    ensure!(
        handles.len() == 1,
        "child display topology lost single-display isolation during resize"
    );
    let sample = sample_monitor_for_resize(handles[0], Some(expected_slot))?;
    let final_desktop = observe_thread_desktop(expected_desktop)?;
    ensure!(
        before.handle == final_desktop.handle
            && before.name == final_desktop.name
            && before.receives_input == final_desktop.receives_input,
        "workstation worker desktop changed during display observation"
    );
    worker.recheck()?;
    worker.require_supervised_child()?;
    Ok(sample)
}

#[derive(Default)]
struct HandleScan {
    handles: Vec<HMONITOR>,
    failure: Option<&'static str>,
}

impl HandleScan {
    fn fail(&mut self, message: &'static str) {
        if self.failure.is_none() {
            self.failure = Some(message);
        }
    }

    fn visit(&mut self, monitor: HMONITOR) -> bool {
        if self.failure.is_some() {
            return false;
        }
        if self.handles.len() >= MAX_DISPLAYS {
            self.fail("workstation display topology exceeds its display limit");
            return false;
        }
        let raw = monitor.0 as usize;
        if raw == 0 || raw == usize::MAX {
            self.fail("workstation display handle is malformed");
            return false;
        }
        if self.handles.iter().any(|seen| seen.0 as usize == raw) {
            self.fail("workstation display enumeration is ambiguous");
            return false;
        }
        self.handles.push(monitor);
        true
    }
}

fn enumerate_monitor_handles() -> Result<Vec<HMONITOR>> {
    let mut scan = HandleScan::default();
    // SAFETY: `scan` is a live local that outlives this synchronous
    // enumeration; the callback catches panics and only records HMONITOR values.
    let listed = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(visit_monitor_handle),
            LPARAM((&mut scan as *mut HandleScan) as isize),
        )
    };
    if let Some(failure) = scan.failure {
        anyhow::bail!("{failure}");
    }
    ensure!(
        listed.as_bool(),
        "cannot enumerate workstation child desktop displays"
    );
    ensure!(
        !scan.handles.is_empty(),
        "workstation child desktop has no displays"
    );
    Ok(scan.handles)
}

unsafe extern "system" fn visit_monitor_handle(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: EnumDisplayMonitors passes the live `&mut HandleScan` from
        // `enumerate_monitor_handles` for this synchronous callback.
        let scan = unsafe { &mut *(lparam.0 as *mut HandleScan) };
        scan.visit(monitor)
    }));
    match outcome {
        Ok(continue_enumeration) => continue_enumeration.into(),
        Err(_) => {
            // SAFETY: The same live `&mut HandleScan` remains valid in the
            // catch handler; `fail` only stores a static message.
            let scan = unsafe { &mut *(lparam.0 as *mut HandleScan) };
            scan.fail("workstation display enumeration panicked");
            false.into()
        }
    }
}

fn sample_monitor(monitor: HMONITOR) -> Result<MonitorSample> {
    match sample_monitor_for_resize(monitor, None)? {
        ResizeSample::Complete(sample) => Ok(sample),
        ResizeSample::TransientMode(_) => {
            anyhow::bail!("workstation display mode does not match its monitor")
        }
    }
}

fn sample_monitor_for_resize(
    monitor: HMONITOR,
    expected_slot: Option<u64>,
) -> Result<ResizeSample> {
    let display = monitor_display(monitor)?;
    validate_display(&display)?;
    if normalized_device_label(&display.device).is_empty() {
        anyhow::bail!("workstation display name is invalid");
    }
    let identity = MonitorIdentity::from_display(&display);
    if let Some(expected) = expected_slot
        && (display_slot_id(&identity.device) != expected
            || identity.flags & MONITORINFOF_PRIMARY == 0)
    {
        anyhow::bail!("workstation display slot changed during resize");
    }
    let orientation = match monitor_orientation_for_resize(&display.device, display.monitor_rect) {
        Ok(orientation) => orientation,
        Err(ModeSampleError::TransientModeTransition) => {
            return Ok(ResizeSample::TransientMode(identity));
        }
        Err(ModeSampleError::Fatal(error)) => return Err(error),
    };
    let (width, height) = rect_size(display.monitor_rect)?;
    if !orientation.matches_dimensions(width, height) {
        return Ok(ResizeSample::TransientMode(identity));
    }
    Ok(ResizeSample::Complete(MonitorSample {
        display,
        orientation,
    }))
}

fn monitor_orientation_for_resize(
    device: &str,
    monitor_rect: [i32; 4],
) -> std::result::Result<Orientation, ModeSampleError> {
    let wide: Vec<u16> = device.encode_utf16().chain(Some(0)).collect();
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `wide` is NUL-terminated, `mode.dmSize` matches DEVMODEW, and the
    // call only reads the current display mode into the live local.
    let found =
        unsafe { EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) }
            .as_bool();
    if !found {
        return Err(ModeSampleError::Fatal(anyhow::anyhow!(
            "workstation display mode is unavailable"
        )));
    }
    validate_display_mode_for_resize(&mode, monitor_rect)
}

#[cfg(test)]
fn validate_display_mode(mode: &DEVMODEW, monitor_rect: [i32; 4]) -> Result<Orientation> {
    match validate_display_mode_for_resize(mode, monitor_rect) {
        Ok(orientation) => Ok(orientation),
        Err(ModeSampleError::TransientModeTransition) => {
            anyhow::bail!("workstation display mode does not match its monitor")
        }
        Err(ModeSampleError::Fatal(error)) => Err(error),
    }
}

fn validate_display_mode_for_resize(
    mode: &DEVMODEW,
    monitor_rect: [i32; 4],
) -> std::result::Result<Orientation, ModeSampleError> {
    let required = DM_POSITION.0 | DM_DISPLAYORIENTATION.0 | DM_PELSWIDTH.0 | DM_PELSHEIGHT.0;
    if mode.dmFields.0 & required != required {
        return Err(ModeSampleError::Fatal(anyhow::anyhow!(
            "workstation display mode is incomplete"
        )));
    }
    let (width, height) = rect_size(monitor_rect).map_err(ModeSampleError::Fatal)?;
    let [left, top, _, _] = monitor_rect;
    // SAFETY: EnumDisplaySettingsW initializes the display members of the
    // DEVMODE union for the current display mode.
    let position = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
    // SAFETY: The same display union member carries the current orientation.
    let rotation = unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
    if position.x != left
        || position.y != top
        || mode.dmPelsWidth != width
        || mode.dmPelsHeight != height
    {
        return Err(ModeSampleError::TransientModeTransition);
    }
    orientation_from_mode(rotation, width, height).ok_or_else(|| {
        ModeSampleError::Fatal(anyhow::anyhow!(
            "workstation display orientation is unsupported"
        ))
    })
}

fn orientation_from_mode(rotation: u32, width: u32, height: u32) -> Option<Orientation> {
    if width == 0 || height == 0 {
        return None;
    }
    let normal = match rotation {
        r if r == DMDO_DEFAULT.0 || r == DMDO_90.0 => true,
        r if r == DMDO_180.0 || r == DMDO_270.0 => false,
        _ => return None,
    };
    Some(match (width >= height, normal) {
        (true, true) => Orientation::Landscape,
        (true, false) => Orientation::LandscapeFlipped,
        (false, true) => Orientation::Portrait,
        (false, false) => Orientation::PortraitFlipped,
    })
}

fn rect_size(rect: [i32; 4]) -> Result<(u32, u32)> {
    let [left, top, right, bottom] = rect;
    let width = right
        .checked_sub(left)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .context("workstation display geometry is malformed")?;
    let height = bottom
        .checked_sub(top)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .context("workstation display geometry is malformed")?;
    Ok((width, height))
}

/// Matches `WindowFormat::from_negotiated` in the session feed.
fn scale_percent(dpi: u32) -> Result<u16> {
    ensure!(dpi != 0, "workstation display dpi is unavailable");
    let scale = u16::try_from((u64::from(dpi) * 100 + 48) / 96)
        .context("workstation display scale is unavailable")?;
    ensure!(
        (50..=500).contains(&scale),
        "workstation display scale is unsupported"
    );
    Ok(scale)
}

fn normalized_device_label(device: &str) -> String {
    device.trim().to_lowercase()
}

fn display_slot_id(device: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(DISPLAY_SLOT_DOMAIN);
    hasher.update(normalized_device_label(device).as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let id = u64::from_le_bytes(bytes);
    if id == 0 { 1 } else { id }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINTL;

    const DISPLAY1: &str = r"\\.\DISPLAY1";
    const DISPLAY2: &str = r"\\.\DISPLAY2";

    fn sample(
        device: &str,
        monitor: usize,
        rect: [i32; 4],
        work: [i32; 4],
        primary: bool,
        dpi: u32,
        orientation: Orientation,
    ) -> MonitorSample {
        MonitorSample {
            display: DisplayEvidence {
                monitor,
                device: device.into(),
                monitor_rect: rect,
                work_rect: work,
                flags: if primary { MONITORINFOF_PRIMARY } else { 0 },
                dpi_x: dpi,
                dpi_y: dpi,
            },
            orientation,
        }
    }

    fn primary() -> MonitorSample {
        sample(
            DISPLAY1,
            0x1000,
            [0, 0, 1920, 1080],
            [0, 0, 1920, 1040],
            true,
            144,
            Orientation::Landscape,
        )
    }

    #[test]
    fn diagnostic_omits_monitor_identity_but_rejects_replacement() {
        let first = DisplaySnapshot::from_monitors(vec![primary()]).unwrap();
        assert_eq!(
            geometry_report(&first, &first).unwrap(),
            serde_json::json!([{
                "width": 1920, "height": 1080, "primary": true,
                "scale_pct": 150, "orientation": "landscape"
            }])
        );
        let mut changed = first.clone();
        changed.monitors[0].display.monitor += 1;
        assert!(geometry_report(&first, &changed).is_err());
    }

    fn mode(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        rotation: windows::Win32::Graphics::Gdi::DEVMODE_DISPLAY_ORIENTATION,
    ) -> DEVMODEW {
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            dmFields: DM_POSITION | DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT,
            dmPelsWidth: width,
            dmPelsHeight: height,
            ..Default::default()
        };
        mode.Anonymous1.Anonymous2.dmPosition = POINTL { x, y };
        mode.Anonymous1.Anonymous2.dmDisplayOrientation = rotation;
        mode
    }

    #[test]
    fn orientation_respects_rotation_and_actual_oriented_size() {
        let cases = [
            (DMDO_DEFAULT.0, 1920, 1080, Some(Orientation::Landscape)),
            (DMDO_DEFAULT.0, 1080, 1920, Some(Orientation::Portrait)),
            (DMDO_90.0, 1080, 1920, Some(Orientation::Portrait)),
            (DMDO_90.0, 1920, 1080, Some(Orientation::Landscape)),
            (DMDO_180.0, 1920, 1080, Some(Orientation::LandscapeFlipped)),
            (DMDO_180.0, 1080, 1920, Some(Orientation::PortraitFlipped)),
            (DMDO_270.0, 1080, 1920, Some(Orientation::PortraitFlipped)),
            (DMDO_270.0, 1920, 1080, Some(Orientation::LandscapeFlipped)),
            (DMDO_DEFAULT.0, 1920, 1920, Some(Orientation::Landscape)),
            (4, 1920, 1080, None),
            (DMDO_DEFAULT.0, 0, 1080, None),
            (DMDO_DEFAULT.0, 1920, 0, None),
        ];
        for (rotation, width, height, expected) in cases {
            let mapped = orientation_from_mode(rotation, width, height);
            assert_eq!(mapped, expected);
            if let Some(orientation) = mapped {
                assert!(orientation.matches_dimensions(width, height));
            }
        }
    }

    #[test]
    fn display_mode_must_match_monitor_geometry_and_fields() {
        let rect = [0, 0, 1920, 1080];
        assert_eq!(
            validate_display_mode(&mode(0, 0, 1920, 1080, DMDO_DEFAULT), rect).unwrap(),
            Orientation::Landscape
        );
        let portrait = [-1080, 0, 0, 1920];
        assert_eq!(
            validate_display_mode(&mode(-1080, 0, 1080, 1920, DMDO_270), portrait).unwrap(),
            Orientation::PortraitFlipped
        );
        let native_portrait = [0, 0, 1080, 1920];
        assert_eq!(
            validate_display_mode(&mode(0, 0, 1080, 1920, DMDO_DEFAULT), native_portrait).unwrap(),
            Orientation::Portrait
        );

        assert!(validate_display_mode(&mode(1, 0, 1920, 1080, DMDO_DEFAULT), rect).is_err());
        assert!(validate_display_mode(&mode(0, 1, 1920, 1080, DMDO_DEFAULT), rect).is_err());
        assert!(validate_display_mode(&mode(0, 0, 1920, 1200, DMDO_DEFAULT), rect).is_err());
        assert!(validate_display_mode(&mode(0, 0, 1280, 1080, DMDO_DEFAULT), rect).is_err());
        assert!(validate_display_mode(&mode(0, 0, 1920, 1080, DMDO_180), portrait).is_err());
        let mut incomplete = mode(0, 0, 1920, 1080, DMDO_DEFAULT);
        incomplete.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
        assert!(validate_display_mode(&incomplete, rect).is_err());
        let mut unsupported = mode(0, 0, 1920, 1080, DMDO_DEFAULT);
        unsupported.Anonymous1.Anonymous2.dmDisplayOrientation.0 = 4;
        assert!(validate_display_mode(&unsupported, rect).is_err());
        assert!(
            validate_display_mode(&mode(0, 0, 1920, 1080, DMDO_DEFAULT), [0, 0, 0, 1080]).is_err()
        );
        // Resize classifier distinguishes mid-transition rect/DEVMODE mismatch
        // (transient) from incomplete/unsupported modes or malformed rects (fatal).
        assert!(matches!(
            validate_display_mode_for_resize(&mode(0, 0, 1080, 1920, DMDO_90), rect),
            Err(ModeSampleError::TransientModeTransition)
        ));
        assert!(matches!(
            validate_display_mode_for_resize(&incomplete, rect),
            Err(ModeSampleError::Fatal(_))
        ));
        assert!(matches!(
            validate_display_mode_for_resize(&unsupported, rect),
            Err(ModeSampleError::Fatal(_))
        ));
        assert!(matches!(
            validate_display_mode_for_resize(
                &mode(0, 0, 1920, 1080, DMDO_DEFAULT),
                [0, 0, 0, 1080]
            ),
            Err(ModeSampleError::Fatal(_))
        ));
    }

    #[test]
    fn scale_matches_session_feed_window_format_formula() {
        for (dpi, expected) in [
            (48, 50),
            (72, 75),
            (96, 100),
            (120, 125),
            (144, 150),
            (168, 175),
            (192, 200),
            (480, 500),
        ] {
            assert_eq!(scale_percent(dpi).unwrap(), expected);
            assert_eq!(
                expected,
                u16::try_from((u64::from(dpi) * 100 + 48) / 96).unwrap()
            );
        }
        assert!(scale_percent(0).is_err());
        assert!(scale_percent(47).is_err());
        assert!(scale_percent(481).is_err());
        assert!(scale_percent(u32::MAX).is_err());
    }

    #[test]
    fn display_slots_are_stable_nonzero_domain_separated_hashes() {
        let first = display_slot_id(DISPLAY1);
        assert_ne!(first, 0);
        assert_eq!(first, display_slot_id(r" \\.\display1 "));
        assert_ne!(first, display_slot_id(DISPLAY2));
        let raw = Sha256::digest(normalized_device_label(DISPLAY1).as_bytes());
        let raw_id = u64::from_le_bytes(raw[..8].try_into().unwrap());
        assert_ne!(first, raw_id);
    }

    #[test]
    fn snapshot_builds_validated_topology_from_full_private_identity() {
        let secondary = sample(
            DISPLAY2,
            0x2000,
            [-1080, 0, 0, 1920],
            [-1080, 0, 0, 1880],
            false,
            96,
            Orientation::PortraitFlipped,
        );
        let snapshot = DisplaySnapshot::from_monitors(vec![secondary, primary()]).unwrap();
        let displays = snapshot.displays().unwrap();
        let left = displays.iter().find(|display| display.x == -1080).unwrap();
        let main = displays.iter().find(|display| display.x == 0).unwrap();
        assert_eq!(
            (left.width, left.height, left.scale_pct, left.primary),
            (1080, 1920, 100, false)
        );
        assert_eq!(left.orientation, Orientation::PortraitFlipped);
        assert_eq!(left.id, display_slot_id(DISPLAY2));
        assert_eq!(
            (main.width, main.height, main.scale_pct, main.primary),
            (1920, 1080, 150, true)
        );
        assert_eq!(main.orientation, Orientation::Landscape);
        assert_eq!(main.id, display_slot_id(DISPLAY1));
        let topology = snapshot.topology().unwrap();
        assert_eq!(topology.displays().len(), 2);
        assert!(topology == Topology::new(&displays).unwrap());
        validate_target_display(&snapshot, &primary().display).unwrap();
        let mut wrong = primary().display;
        wrong.flags = 0;
        assert!(validate_target_display(&snapshot, &wrong).is_err());
        wrong = primary().display;
        wrong.monitor = 0x3000;
        assert!(validate_target_display(&snapshot, &wrong).is_err());
    }

    #[test]
    fn desktop_pin_accepts_only_a_valid_shell_work_area_change_on_the_same_panel() {
        let mut initial = primary();
        initial.display.monitor_rect = [0, 0, 1600, 900];
        initial.display.work_rect = [0, 0, 1525, 900];
        initial.display.dpi_x = 120;
        initial.display.dpi_y = 120;
        let before = DisplaySnapshot::from_monitors(vec![initial.clone()]).unwrap();
        initial.display.work_rect = [0, 0, 1540, 900];
        let settled = DisplaySnapshot::from_monitors(vec![initial.clone()]).unwrap();
        assert!(before != settled); // Window-bound comparisons stay exact.
        assert!(before.same_desktop(settled));
        for invalid in [[0, 0, 1601, 900], [0, 0, 0, 900], [-1, 0, 1540, 900]] {
            initial.display.work_rect = invalid;
            assert!(DisplaySnapshot::from_monitors(vec![initial.clone()]).is_err());
        }
    }

    #[test]
    fn snapshot_rejects_incomplete_ambiguous_or_changed_evidence() {
        let base = DisplaySnapshot::from_monitors(vec![primary()]).unwrap();
        let changed = [
            {
                let mut value = primary();
                value.display.monitor = 0x1001;
                value
            },
            {
                let mut value = primary();
                value.display.device = r"\\.\DISPLAY3".into();
                value
            },
            {
                let mut value = primary();
                value.display.dpi_x = 120;
                value.display.dpi_y = 120;
                value
            },
            {
                let mut value = primary();
                value.orientation = Orientation::LandscapeFlipped;
                value
            },
            {
                let mut value = primary();
                value.display.monitor_rect = [-1920, 0, 0, 1080];
                value.display.work_rect = [-1920, 0, 0, 1040];
                value
            },
        ];
        for value in changed {
            let next = DisplaySnapshot::from_monitors(vec![value]).unwrap();
            assert!(base != next);
            assert!(!base.same_desktop(next));
        }

        assert!(DisplaySnapshot::from_monitors(vec![]).is_err());
        let mut no_primary = primary();
        no_primary.display.flags = 0;
        assert!(DisplaySnapshot::from_monitors(vec![no_primary]).is_err());
        let mut second_primary = sample(
            DISPLAY2,
            0x2000,
            [-1920, 0, 0, 1080],
            [-1920, 0, 0, 1040],
            true,
            96,
            Orientation::Landscape,
        );
        assert!(DisplaySnapshot::from_monitors(vec![primary(), second_primary.clone()]).is_err());
        second_primary.display.flags = 0;
        second_primary.display.monitor = primary().display.monitor;
        assert!(DisplaySnapshot::from_monitors(vec![primary(), second_primary]).is_err());
        let duplicate_device = sample(
            r"\\.\display1",
            0x2000,
            [-1920, 0, 0, 1080],
            [-1920, 0, 0, 1040],
            false,
            96,
            Orientation::Landscape,
        );
        assert!(DisplaySnapshot::from_monitors(vec![primary(), duplicate_device]).is_err());
        let mut bad_orientation = primary();
        bad_orientation.orientation = Orientation::Portrait;
        assert!(DisplaySnapshot::from_monitors(vec![bad_orientation]).is_err());
        let mut bad_dpi = primary();
        bad_dpi.display.dpi_x = 120;
        assert!(DisplaySnapshot::from_monitors(vec![bad_dpi]).is_err());
        let mut too_many = Vec::new();
        for index in 0..(MAX_DISPLAYS + 1) {
            too_many.push(sample(
                &format!(r"\\.\DISPLAY{}", index + 1),
                0x1000 + index,
                [0, 0, 1920, 1080],
                [0, 0, 1920, 1040],
                index == 0,
                96,
                Orientation::Landscape,
            ));
        }
        assert!(DisplaySnapshot::from_monitors(too_many).is_err());

        let mut secret = primary();
        secret.display.device = "SecretDisplayName".repeat(3);
        let error = DisplaySnapshot::from_monitors(vec![secret])
            .err()
            .expect("invalid monitor metadata")
            .to_string();
        assert!(!error.contains("SecretDisplayName"));
        let mut secret = primary();
        secret.display.monitor = 0x1357_2468;
        secret.display.work_rect = [0, 0, 9999, 9999];
        let error = DisplaySnapshot::from_monitors(vec![secret])
            .err()
            .expect("invalid monitor metadata")
            .to_string();
        assert!(!error.contains("1357") && !error.contains("2468"));
    }

    #[test]
    fn resize_pair_classification_rejects_monitor_identity_and_slot_changes() {
        let slot1 = display_slot_id(DISPLAY1);
        let first = primary();
        let first_id = MonitorIdentity::from_display(&first.display);

        // Identical complete samples -> Stable.
        assert!(matches!(
            classify_resize_pair(
                ResizeSample::Complete(first.clone()),
                ResizeSample::Complete(first.clone()),
                slot1
            )
            .unwrap(),
            ResizePairOutcome::Stable(_, _)
        ));

        // Same monitor identity (HMONITOR, device, slot, primary flag) with
        // updated geometry/DPI/orientation -> TransientGeometryChange.
        let mut resized = first.clone();
        resized.display.monitor_rect = [0, 0, 900, 1600];
        resized.display.work_rect = [0, 0, 900, 1560];
        resized.display.dpi_x = 144;
        resized.display.dpi_y = 144;
        resized.orientation = Orientation::Portrait;
        assert!(matches!(
            classify_resize_pair(
                ResizeSample::Complete(first.clone()),
                ResizeSample::Complete(resized),
                slot1
            )
            .unwrap(),
            ResizePairOutcome::TransientGeometryChange
        ));

        // Transient mode mismatch on the exact same monitor identity -> TransientGeometryChange.
        assert!(matches!(
            classify_resize_pair(
                ResizeSample::Complete(first.clone()),
                ResizeSample::TransientMode(first_id.clone()),
                slot1
            )
            .unwrap(),
            ResizePairOutcome::TransientGeometryChange
        ));

        // Different HMONITOR handle between samples -> Fatal error, EVEN when
        // either or both samples hit a transient mode mismatch on the same slot.
        let mut changed_hmonitor = first.clone();
        changed_hmonitor.display.monitor = 0x2000;
        let changed_id = MonitorIdentity::from_display(&changed_hmonitor.display);
        assert!(
            classify_resize_pair(
                ResizeSample::Complete(first.clone()),
                ResizeSample::Complete(changed_hmonitor),
                slot1
            )
            .is_err()
        );
        assert!(
            classify_resize_pair(
                ResizeSample::Complete(first.clone()),
                ResizeSample::TransientMode(changed_id.clone()),
                slot1
            )
            .is_err()
        );
        assert!(
            classify_resize_pair(
                ResizeSample::TransientMode(changed_id.clone()),
                ResizeSample::Complete(first.clone()),
                slot1
            )
            .is_err()
        );
        assert!(
            classify_resize_pair(
                ResizeSample::TransientMode(first_id),
                ResizeSample::TransientMode(changed_id),
                slot1
            )
            .is_err()
        );

        // Different display slot -> Fatal error.
        let mut changed_device = first.clone();
        changed_device.display.device = DISPLAY2.into();
        assert!(
            classify_resize_pair(
                ResizeSample::Complete(first),
                ResizeSample::Complete(changed_device.clone()),
                slot1
            )
            .is_err()
        );
        assert!(
            classify_resize_pair(
                ResizeSample::Complete(changed_device.clone()),
                ResizeSample::Complete(changed_device),
                slot1
            )
            .is_err()
        );

        // Unclassified EnumDisplaySettingsW lookup failure -> Fatal, never transient.
        assert!(matches!(
            monitor_orientation_for_resize(
                r"\\.\NONEXISTENT_WORKSTATION_DISPLAY_999",
                [0, 0, 1920, 1080]
            ),
            Err(ModeSampleError::Fatal(_))
        ));
    }
}
