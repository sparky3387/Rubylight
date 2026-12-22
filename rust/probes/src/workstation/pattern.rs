//! Bounded workstation capture-and-encode diagnostic proof.
//!
//! The probe creates its own small, no-activation, borderless Win32 window,
//! paints a changing synthetic two-color pattern with GDI (no text), and asks
//! Windows Graphics Capture to capture only that exact, verified window and
//! process through a client-area window target with the cursor off. It never
//! accepts a caller-supplied window handle, never opens a display capture or
//! fallback, and never uses Desktop Duplication. A frame is accepted only when
//! its pixel size matches the owned window's client area, sampled marker pixels
//! match the expected phase on both sides, and the marker colors change between
//! validated frames. The validated frames are then submitted to the existing
//! native hardware encoder for H.264. An encoder open failure is reported
//! separately from the verified capture. Hardware availability stays unknown.
//! The window and graphics resources are owned by RAII guards so every exit
//! path cleans them up. It writes no files, captures no audio or input, uses no
//! network or installed host, performs no physical desktop capture, and makes
//! no changes to privacy, display, driver, or system settings.

use anyhow::{Context, Result, bail, ensure};
use butterpollo_config::config::Config;
use butterpollo_media_policy::rtsp::Negotiated;
use butterpollo_win_graphics::{
    capture::{ExactWindow, GpuImage, Image, Pixel, enable_dpi_awareness},
    encoder::{Encoded, Encoder, Unit},
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HMODULE, HWND, LPARAM,
            LRESULT, RECT, WPARAM,
        },
        Graphics::Gdi::{
            BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HGDIOBJ,
            InvalidateRect, PAINTSTRUCT, UpdateWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW,
            RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, UnregisterClassW,
            WM_CLOSE, WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_POPUP,
        },
    },
    core::{PCWSTR, w},
};

const WINDOW_WIDTH: i32 = 320;
// Divisible by 64 with the width, so hardware encoders need no padded crop.
const WINDOW_HEIGHT: i32 = 192;
const VALIDATED_FRAMES: usize = super::PATTERN_FRAMES;
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);
const ENCODER_TIMEOUT: Duration = Duration::from_secs(5);
const ENCODER_FPS: u32 = 30;
const ENCODER_BITRATE_KBPS: u32 = 4_000;
const MARKER_TOLERANCE: u8 = 32;
const MARKER_CHANGE_CHANNEL: u8 = 64;
const PATTERN_CLASS: PCWSTR = w!("RubylightWorkstationPatternProbe");

/// The two synthetic phases. Both halves contain a pure primary color and the
/// phases swap red and blue, so the marker colors visibly change between
/// accepted frames without relying on subtle color differences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    RedLeftBlueRight,
    BlueLeftRedRight,
}

impl Phase {
    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];

    fn from_index(index: u8) -> Self {
        if index.is_multiple_of(2) {
            Self::RedLeftBlueRight
        } else {
            Self::BlueLeftRedRight
        }
    }

    fn index(self) -> u32 {
        match self {
            Self::RedLeftBlueRight => 0,
            Self::BlueLeftRedRight => 1,
        }
    }

    fn colors(self) -> ([u8; 3], [u8; 3]) {
        match self {
            Self::RedLeftBlueRight => (Self::RED, Self::BLUE),
            Self::BlueLeftRedRight => (Self::BLUE, Self::RED),
        }
    }

    fn colorref([r, g, b]: [u8; 3]) -> COLORREF {
        COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MarkerReport {
    samples: usize,
    left: [u8; 3],
    right: [u8; 3],
}

/// Where the marker samples are read, in pixels. The columns sit inside the
/// left and right halves and the rows include the top and bottom regions, so a
/// frame that included outside content or a window border around the pattern
/// would fail.
fn marker_positions(width: u32, height: u32) -> Result<[(Side, u32, u32); 6]> {
    ensure!(
        width >= 8 && height >= 8,
        "captured frame is too small for marker samples"
    );
    let left_x = width / 8;
    let right_x = width - 1 - width / 8;
    let rows = [height / 8, height / 2, height - 1 - height / 8];
    let mut positions = [(Side::Left, 0, 0); 6];
    for (index, row) in rows.into_iter().enumerate() {
        positions[index] = (Side::Left, left_x, row);
        positions[index + 3] = (Side::Right, right_x, row);
    }
    Ok(positions)
}

fn rgb_matches(actual: [u8; 3], expected: [u8; 3]) -> bool {
    actual
        .iter()
        .zip(expected.iter())
        .all(|(actual, expected)| actual.abs_diff(*expected) <= MARKER_TOLERANCE)
}

fn channel_distance(a: [u8; 3], b: [u8; 3]) -> u8 {
    a.iter()
        .zip(b.iter())
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

fn markers_changed(previous: MarkerReport, next: MarkerReport) -> bool {
    channel_distance(previous.left, next.left) >= MARKER_CHANGE_CHANNEL
        && channel_distance(previous.right, next.right) >= MARKER_CHANGE_CHANNEL
}

fn sample_rgb(image: &Image, x: u32, y: u32) -> Result<[u8; 3]> {
    ensure!(
        x < image.width && y < image.height,
        "marker sample lies outside the image"
    );
    match image.pixel {
        Pixel::Bgra8 => {
            let offset = (y as usize)
                .checked_mul(image.stride)
                .and_then(|row| row.checked_add(x as usize * 4))
                .context("marker sample offset overflow")?;
            ensure!(
                offset + 4 <= image.bytes.len(),
                "marker sample lies outside the image data"
            );
            Ok([
                image.bytes[offset + 2],
                image.bytes[offset + 1],
                image.bytes[offset],
            ])
        }
        Pixel::RgbaF16 => {
            let offset = (y as usize)
                .checked_mul(image.stride)
                .and_then(|row| row.checked_add(x as usize * 8))
                .context("marker sample offset overflow")?;
            ensure!(
                offset + 8 <= image.bytes.len(),
                "marker sample lies outside the image data"
            );
            let read = |offset: usize| {
                half::f16::from_le_bytes([image.bytes[offset], image.bytes[offset + 1]]).to_f32()
            };
            let to_code = |value: f32| -> u8 {
                if value.is_finite() {
                    (value.clamp(0.0, 1.0) * 255.0).round() as u8
                } else if value > 0.0 {
                    255
                } else {
                    0
                }
            };
            Ok([
                to_code(read(offset)),
                to_code(read(offset + 2)),
                to_code(read(offset + 4)),
            ])
        }
        Pixel::Rgba10Pq => bail!("unsupported capture pixel format for marker samples"),
    }
}

fn verify_markers(phase: Phase, image: &Image) -> Result<MarkerReport> {
    let (expected_left, expected_right) = phase.colors();
    let positions = marker_positions(image.width, image.height)?;
    let mut left = None;
    let mut right = None;
    for (side, x, y) in positions {
        let actual = sample_rgb(image, x, y)?;
        let expected = match side {
            Side::Left => expected_left,
            Side::Right => expected_right,
        };
        ensure!(
            rgb_matches(actual, expected),
            "marker {side:?} color does not match the expected phase"
        );
        match side {
            Side::Left => left = Some(actual),
            Side::Right => right = Some(actual),
        }
    }
    Ok(MarkerReport {
        samples: positions.len(),
        left: left.unwrap_or(expected_left),
        right: right.unwrap_or(expected_right),
    })
}

static PAINT_PHASE: AtomicU32 = AtomicU32::new(0);

/// The probe's own borderless, non-activating window. Destruction and class
/// unregistration happen on drop, including every failure path.
struct PatternWindow {
    hwnd: HWND,
    module: HMODULE,
    registered: bool,
}

impl PatternWindow {
    fn create() -> Result<Self> {
        // SAFETY: module and class pointers are live locals or static literals,
        // and CreateWindowExW creates a window on this thread that the returned
        // guard destroys.
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(pattern_window_proc),
                hInstance: HINSTANCE(module.0),
                lpszClassName: PATTERN_CLASS,
                ..Default::default()
            };
            let atom = RegisterClassW(&class);
            let registered = if atom != 0 {
                true
            } else if GetLastError() == ERROR_CLASS_ALREADY_EXISTS {
                false
            } else {
                bail!("cannot register the pattern probe window class");
            };
            let hwnd = match CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PATTERN_CLASS,
                PCWSTR::null(),
                WS_POPUP,
                32,
                32,
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    if registered {
                        let _ = UnregisterClassW(PATTERN_CLASS, Some(HINSTANCE(module.0)));
                    }
                    return Err(error).context("cannot create the pattern probe window");
                }
            };
            let window = Self {
                hwnd,
                module,
                registered,
            };
            let _ = ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
            pump_messages();
            ensure!(
                IsWindowVisible(window.hwnd).as_bool(),
                "the pattern probe window is not visible"
            );
            Ok(window)
        }
    }

    fn set_phase(&self, phase: Phase) -> Result<()> {
        PAINT_PHASE.store(phase.index(), Ordering::Release);
        // SAFETY: the window belongs to this thread and stays live through the
        // paint request.
        unsafe {
            ensure!(
                InvalidateRect(Some(self.hwnd), None, false).as_bool(),
                "cannot invalidate the pattern probe window"
            );
            ensure!(
                UpdateWindow(self.hwnd).as_bool(),
                "cannot repaint the pattern probe window"
            );
        }
        pump_messages();
        Ok(())
    }
}

impl Drop for PatternWindow {
    fn drop(&mut self) {
        // SAFETY: this guard owns the window and class created on this thread;
        // each resource is released once, and a stale handle only fails.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if self.registered {
                let _ = UnregisterClassW(PATTERN_CLASS, Some(HINSTANCE(self.module.0)));
            }
        }
    }
}

// SAFETY: the window procedure is called by Windows for this process's own
// window; it uses only the supplied handles and static atomic state.
unsafe extern "system" fn pattern_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: BeginPaint and EndPaint bracket this window's paint;
            // GetClientRect fills a live local; the brushes are created and
            // deleted in the same call.
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let phase = Phase::from_index(PAINT_PHASE.load(Ordering::Acquire) as u8);
                let (left_rgb, right_rgb) = phase.colors();
                let middle = rect.left + (rect.right - rect.left) / 2;
                let left = RECT {
                    right: middle,
                    ..rect
                };
                let right = RECT {
                    left: middle,
                    ..rect
                };
                let left_brush = CreateSolidBrush(Phase::colorref(left_rgb));
                let right_brush = CreateSolidBrush(Phase::colorref(right_rgb));
                FillRect(dc, &left, left_brush);
                FillRect(dc, &right, right_brush);
                let _ = DeleteObject(HGDIOBJ(left_brush.0));
                let _ = DeleteObject(HGDIOBJ(right_brush.0));
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        // The probe owns its lifetime; a user close must not abandon cleanup.
        WM_CLOSE => LRESULT(0),
        _ => {
            // SAFETY: DefWindowProcW receives the system-supplied message
            // arguments for this window.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

fn pump_messages() {
    let mut message = MSG::default();
    // SAFETY: `message` is a live local and only this thread's queue is
    // drained; the window procedure runs on this thread.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn consume_encoded(
    frames: &mut usize,
    keyframes: &mut usize,
    bytes: &mut usize,
    output: &[Encoded],
) {
    for unit in output {
        *bytes += unit.bytes.len();
        if unit.idr && !matches!(unit.unit, Unit::Slice { .. }) {
            *keyframes += 1;
        }
        if matches!(unit.unit, Unit::Whole | Unit::Last { .. }) {
            *frames += 1;
        }
    }
}

fn capture_evidence(transitions: usize, samples: usize) -> Value {
    json!({
        "backend": "wgc",
        "window_target": true,
        "client_area": true,
        "cursor_captured": false,
        "exact_client_crop": true,
        "closed_event_required": true,
        "owned_window_verified": true,
        "width": WINDOW_WIDTH,
        "height": WINDOW_HEIGHT,
        "validated_frames": VALIDATED_FRAMES,
        "marker_transitions": transitions,
        "samples_per_frame": samples,
        "markers_verified": true,
    })
}

// On older builds the general WGC path keeps Windows' fixed cursor behavior.
// The probe can only report a cursor-free capture on a known capable build.
fn require_cursor_control(build: Option<u32>) -> Result<()> {
    ensure!(
        build.is_some_and(|build| build >= butterpollo_media_policy::os_gate::WGC_CURSOR_SWITCH),
        "stage=capture_cursor: cursor control is unavailable or unverified"
    );
    Ok(())
}

fn encoder_open_failure(transitions: usize, samples: usize) -> Value {
    json!({
        "stage": "complete",
        "capture": capture_evidence(transitions, samples),
        "encoding": {
            "status": "open_failed",
            "hardware_encoder_available": null,
            "codec": "h264",
            "stage": "encoder_open",
        },
    })
}

/// Only fixed diagnostic codes leave this helper. Driver error strings can
/// contain filenames, window handles, display names or other identifiers.
fn failure_stage(error: &anyhow::Error) -> &'static str {
    const STAGES: &[&str] = &[
        "capture_cursor",
        "capture_frame",
        "capture_geometry",
        "capture_markers",
        "capture_open",
        "capture_readback",
        "capture_window_identity",
        "encoder_drain",
        "encoder_encode",
        "encoder_output",
        "encoder_poll",
        "marker_change",
        "session_policy",
        "window_create",
        "window_geometry",
        "window_owner",
        "window_paint",
        "window_visibility",
    ];
    let text = error.to_string();
    let code = text
        .split(':')
        .next()
        .and_then(|s| s.strip_prefix("stage="));
    STAGES
        .iter()
        .copied()
        .find(|stage| Some(*stage) == code)
        .unwrap_or("unknown")
}

#[cfg(test)]
pub(super) fn run() -> Result<Value> {
    run_inner(|| Ok(()), || Ok(())).map_err(|error| anyhow::anyhow!(failure_stage(&error)))
}

pub(super) fn run_child(
    parent: u32,
    child: u32,
    link: &super::observer::GuardedLink,
) -> Result<Value> {
    // The limited child may lack a local view of the parent relationship.
    // Only the owning console can corroborate that observation. No external
    // window, capture target or production worker binding is accepted here.
    let local =
        butterpollo_win_io::workstation::identity::WorkerObservation::capture(parent, child)
            .map_err(|_| anyhow::anyhow!("session_policy"))?;
    let confirm = || {
        link.verify_observation(&local)
            .context("stage=session_policy")
    };
    let proof = || {
        confirm()?;
        let report = run_inner(|| local.recheck().context("stage=session_policy"), confirm)?;
        confirm()?;
        Ok(report)
    };
    proof().map_err(|error| anyhow::anyhow!(failure_stage(&error)))
}

fn run_inner(recheck: impl Fn() -> Result<()>, confirm: impl Fn() -> Result<()>) -> Result<Value> {
    recheck()?;
    require_cursor_control(butterpollo_win_io::workstation::windows_build())?;
    enable_dpi_awareness();
    ensure!(
        !butterpollo_win_io::process::is_system(),
        "stage=session_policy: the pattern proof must run as the signed-in desktop user, not SYSTEM"
    );
    let session = butterpollo_win_io::process::current_session().context("stage=session_policy")?;
    ensure!(
        session != 0,
        "stage=session_policy: the pattern proof requires an interactive session"
    );
    let window = PatternWindow::create().context("stage=window_create")?;
    let pid = std::process::id();
    let handle = window.hwnd.0 as usize;

    let mut owner = 0u32;
    // SAFETY: GetWindowThreadProcessId writes only into the live local `owner`.
    unsafe {
        GetWindowThreadProcessId(window.hwnd, Some(&mut owner));
    }
    ensure!(
        owner == pid,
        "stage=window_owner: the pattern window is not owned by this process"
    );

    let mut client = RECT::default();
    // SAFETY: `client` is a live local filled by GetClientRect for this window.
    unsafe { GetClientRect(window.hwnd, &mut client) }.context("stage=window_geometry")?;
    ensure!(
        client.right - client.left == WINDOW_WIDTH && client.bottom - client.top == WINDOW_HEIGHT,
        "stage=window_geometry: the pattern window client size is not the expected size"
    );
    // SAFETY: both calls only read the state of this process's live window.
    let (visible, iconic) = unsafe {
        (
            IsWindowVisible(window.hwnd).as_bool(),
            IsIconic(window.hwnd).as_bool(),
        )
    };
    ensure!(
        visible && !iconic,
        "stage=window_visibility: the pattern window is hidden or minimised"
    );

    // Exercise the same strict client-area path as a bound Work application.
    // The diagnostic can only use the synthetic window it just created.
    let tuning = Config::default();
    let mut capture = ExactWindow::open(
        handle,
        pid,
        (WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32),
        false,
        &tuning,
        &recheck,
    )
    .context("stage=capture_open")?;
    window
        .set_phase(Phase::RedLeftBlueRight)
        .context("stage=window_paint")?;

    let capture_deadline = Instant::now() + CAPTURE_TIMEOUT;
    let mut staging = None;
    let mut validated: Vec<Arc<GpuImage>> = Vec::new();
    let mut previous_markers: Option<MarkerReport> = None;
    let mut marker_transitions = 0usize;
    let mut sample_count = 0usize;
    for index in 0..VALIDATED_FRAMES {
        confirm()?;
        recheck()?;
        let phase = Phase::from_index((index % 2) as u8);
        window.set_phase(phase).context("stage=window_paint")?;
        let frame_deadline = (Instant::now() + FRAME_TIMEOUT).min(capture_deadline);
        let mut accepted = false;
        while Instant::now() < frame_deadline {
            pump_messages();
            let Some(image) = capture.next_gpu(0).context("stage=capture_frame")? else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            ensure!(
                image.width == WINDOW_WIDTH as u32 && image.height == WINDOW_HEIGHT as u32,
                "stage=capture_geometry: the captured frame size differs from the owned window client area"
            );
            recheck()?;
            let cpu = image
                .readback(&mut staging)
                .context("stage=capture_readback")?;
            let report = match verify_markers(phase, &cpu) {
                Ok(report) => report,
                Err(_) => continue,
            };
            if let Some(previous) = previous_markers {
                ensure!(
                    markers_changed(previous, report),
                    "stage=marker_change: the marker colors did not change between validated frames"
                );
                marker_transitions += 1;
            }
            previous_markers = Some(report);
            sample_count = report.samples;
            confirm()?;
            validated.push(image);
            accepted = true;
            break;
        }
        ensure!(
            accepted,
            "stage=capture_markers: the expected marker pattern did not appear within the bounded wait"
        );
    }
    ensure!(
        validated.len() == VALIDATED_FRAMES,
        "stage=capture_markers: not enough frames were validated"
    );

    let negotiated = Negotiated {
        width: WINDOW_WIDTH as u32,
        height: WINDOW_HEIGHT as u32,
        fps: ENCODER_FPS,
        rate_millihz: ENCODER_FPS * 1000,
        bitrate_kbps: ENCODER_BITRATE_KBPS,
        codec: 0,
        whole_frames: true,
        ..Default::default()
    };
    capture.recheck().context("stage=capture_window_identity")?;
    let Ok(mut encoder) = Encoder::new_gpu_options(&negotiated, &validated[0], &tuning) else {
        capture.recheck().context("stage=capture_window_identity")?;
        return Ok(encoder_open_failure(marker_transitions, sample_count));
    };
    let encoder_kind = encoder.backend();

    let mut frames_encoded = 0usize;
    let mut keyframes = 0usize;
    let mut bytes = 0usize;
    #[cfg(test)]
    let mut stream = super::round_trip::Loopback::new();
    #[cfg(test)]
    let mut received = Vec::new();
    let encode_deadline = Instant::now() + ENCODER_TIMEOUT;
    for (index, image) in validated.iter().enumerate() {
        capture.recheck().context("stage=capture_window_identity")?;
        let mut output = encoder
            .encode_gpu(image, index == 0, negotiated.bitrate_kbps)
            .context("stage=encoder_encode")?;
        while encoder.pending() {
            capture.recheck().context("stage=capture_window_identity")?;
            output.extend(encoder.poll().context("stage=encoder_poll")?);
            ensure!(
                Instant::now() < encode_deadline,
                "stage=encoder_drain: the hardware encoder did not return its frames in time"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        capture.recheck().context("stage=capture_window_identity")?;
        #[cfg(test)]
        for unit in &output {
            assert!(matches!(unit.unit, Unit::Whole));
            received.extend(stream.deliver(&unit.bytes, unit.idr));
        }
        consume_encoded(&mut frames_encoded, &mut keyframes, &mut bytes, &output);
    }
    ensure!(
        frames_encoded == validated.len(),
        "stage=encoder_output: the hardware encoder did not return every validated frame"
    );
    ensure!(
        keyframes > 0,
        "stage=encoder_output: the hardware encoder returned no keyframe"
    );
    ensure!(
        bytes > 0,
        "stage=encoder_output: the hardware encoder returned no bytes"
    );
    #[cfg(test)]
    if let Some(decoder) = std::env::var_os("RUBYLIGHT_TEST_FFMPEG") {
        verify_decoded(std::path::Path::new(&decoder), received);
    }

    Ok(json!({
        "stage": "complete",
        "capture": capture_evidence(marker_transitions, sample_count),
        "encoding": {
            "status": "encoded",
            "codec": "h264",
            "encoder": encoder_kind,
            "frames_submitted": validated.len(),
            "frames_encoded": frames_encoded,
            "keyframes": keyframes,
            "bytes": bytes,
        },
    }))
}

/// Independent check on frames reassembled by Nightjar in the ignored Windows
/// test. Use pipes only. No external decoder is part of the probe or the host.
#[cfg(test)]
fn verify_decoded(decoder: &std::path::Path, h264: Vec<u8>) {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    assert!(decoder.is_absolute());
    let mut process = Command::new(decoder)
        .args([
            "-nostdin", "-v", "error", "-f", "h264", "-i", "pipe:0", "-pix_fmt", "bgra", "-f",
            "rawvideo", "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the test decoder");
    let mut input = process.stdin.take().unwrap();
    let writer = std::thread::spawn(move || input.write_all(&h264));
    let decoded = process.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(decoded.status.success());
    let stride = WINDOW_WIDTH as usize * 4;
    let frame_size = stride * WINDOW_HEIGHT as usize;
    assert_eq!(decoded.stdout.len(), frame_size * VALIDATED_FRAMES);
    for (index, bytes) in decoded.stdout.chunks_exact(frame_size).enumerate() {
        let frame = Image {
            width: WINDOW_WIDTH as u32,
            height: WINDOW_HEIGHT as u32,
            stride,
            bytes: bytes.to_owned(),
            captured: Instant::now(),
            pixel: Pixel::Bgra8,
        };
        let phase = Phase::from_index((index % 2) as u8);
        assert_eq!(verify_markers(phase, &frame).unwrap().samples, 6);
    }
    println!("Verified {VALIDATED_FRAMES} decoded Nightjar frames, six markers per frame");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn refuses_window_capture_without_a_known_cursor_switch() {
        for build in [None, Some(18362), Some(19040)] {
            let error = require_cursor_control(build).unwrap_err();
            assert_eq!(failure_stage(&error), "capture_cursor");
        }
        assert!(require_cursor_control(Some(19041)).is_ok());
    }

    #[test]
    fn an_open_failure_does_not_establish_that_hardware_is_unavailable() {
        let report = encoder_open_failure(3, 6);
        assert_eq!(report["capture"]["validated_frames"], 4);
        assert_eq!(report["encoding"]["status"], "open_failed");
        assert_eq!(
            report["encoding"]["hardware_encoder_available"],
            Value::Null
        );
    }

    fn split_image(width: u32, height: u32, left: [u8; 3], right: [u8; 3], pixel: Pixel) -> Image {
        let bpp = if pixel == Pixel::RgbaF16 { 8 } else { 4 };
        let stride = width as usize * bpp;
        let mut bytes = vec![0u8; stride * height as usize];
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = if x < width / 2 { left } else { right };
                let offset = y as usize * stride + x as usize * bpp;
                if pixel == Pixel::Bgra8 {
                    bytes[offset..offset + 4].copy_from_slice(&[b, g, r, 255]);
                } else {
                    let rgba = [r, g, b, 255].map(|channel| {
                        half::f16::from_f32(f32::from(channel) / 255.0).to_le_bytes()
                    });
                    for (index, channel) in rgba.into_iter().enumerate() {
                        bytes[offset + index * 2..offset + index * 2 + 2].copy_from_slice(&channel);
                    }
                }
            }
        }
        Image {
            width,
            height,
            stride,
            bytes,
            captured: Instant::now(),
            pixel,
        }
    }

    #[test]
    fn accepts_expected_marker_pattern_and_changed_phase() {
        let (red, blue) = Phase::RedLeftBlueRight.colors();
        let first = split_image(320, 180, red, blue, Pixel::Bgra8);
        let report = verify_markers(Phase::RedLeftBlueRight, &first).unwrap();
        assert_eq!(report.samples, 6);
        assert_eq!(report.left, red);
        assert_eq!(report.right, blue);

        let second = split_image(320, 180, blue, red, Pixel::Bgra8);
        let changed = verify_markers(Phase::BlueLeftRedRight, &second).unwrap();
        assert_eq!(changed.left, blue);
        assert_eq!(changed.right, red);
        assert!(markers_changed(report, changed));
        assert!(verify_markers(Phase::BlueLeftRedRight, &first).is_err());
    }

    #[test]
    fn accepts_fp16_marker_pattern_with_primary_colors() {
        let (red, blue) = Phase::RedLeftBlueRight.colors();
        let image = split_image(80, 60, red, blue, Pixel::RgbaF16);
        let report = verify_markers(Phase::RedLeftBlueRight, &image).unwrap();
        assert_eq!(report.samples, 6);
        assert_eq!(report.left, red);
        assert_eq!(report.right, blue);
    }

    #[test]
    fn rejects_outside_content_and_wrong_markers() {
        let (red, blue) = Phase::RedLeftBlueRight.colors();
        let image = split_image(320, 180, red, blue, Pixel::Bgra8);
        let mut outside = image.bytes.clone();
        // Replace one right-side sample at the middle row with white.
        let (Side::Right, x, y) = marker_positions(320, 180).unwrap()[4] else {
            unreachable!();
        };
        let offset = y as usize * image.stride + x as usize * 4;
        outside[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
        let outside = Image {
            bytes: outside,
            ..image
        };
        assert!(verify_markers(Phase::RedLeftBlueRight, &outside).is_err());

        let desktop = split_image(320, 180, [96, 96, 96], [32, 160, 32], Pixel::Bgra8);
        assert!(verify_markers(Phase::RedLeftBlueRight, &desktop).is_err());
    }

    #[test]
    fn marker_tolerance_accepts_small_drift_and_rejects_other_colors() {
        assert!(rgb_matches([230, 20, 10], [255, 0, 0]));
        assert!(rgb_matches([0, 20, 240], [0, 0, 255]));
        assert!(!rgb_matches([210, 20, 10], [255, 0, 0]));
        assert!(!rgb_matches([0, 0, 0], [255, 0, 0]));
        assert!(!rgb_matches([255, 255, 255], [255, 0, 0]));
    }

    #[test]
    fn marker_positions_are_inside_both_halves_and_edges() {
        let positions = marker_positions(320, 180).unwrap();
        assert_eq!(positions.len(), 6);
        for (side, x, y) in positions {
            assert!(y > 0 && y < 179);
            match side {
                Side::Left => assert!(x < 160),
                Side::Right => assert!(x >= 160),
            }
        }
        assert!(marker_positions(7, 8).is_err());
    }

    #[test]
    fn diagnostics_only_include_known_stage_codes() {
        let detail = anyhow::anyhow!("sensitive detail").context("stage=capture_open");
        assert_eq!(failure_stage(&detail), "capture_open");
        assert_eq!(
            failure_stage(&anyhow::anyhow!("stage=private: detail")),
            "unknown"
        );
    }
}
