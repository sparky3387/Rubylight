//! MCP tool definitions and `ServerHandler` implementation for `rubylight-mcp`.
//!
//! Profile A (`computer-use`, 9 tools) is always registered.
//! Profile B (`diagnostics`, 8 `dev_*` tools) is registered ONLY when `--dev`
//! is enabled at server construction time, keeping the default tool list
//! minimal and free of diagnostic/process-control surfaces.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, tool, tool_handler, tool_router};
use rubylight_native_api::mcp_ipc::{
    AgentControlAction as WireAgentControlAction, CaptureCrop, CaptureFormat as WireCaptureFormat,
    DevConfigAction as WireDevConfigAction, DevFaultKind as WireDevFaultKind, FrameCaptureResult,
    McpOp, McpProfile, McpResult, MouseActionKind as WireMouseActionKind, MouseActionReq,
    MouseButton as WireMouseButton,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::image_util::{
    DecodedFrame, crop_and_resize, crop_and_resize_cow, current_unix_ms,
    decode_capture_to_rgba_with_meta, decode_encoded_bytes_to_rgba_with_ts, encode_image,
    is_blank_frame, pixel_diff_pct, take_capture_encoded_payload,
};
use crate::ipc::{McpClientError, McpIpcClient};
use crate::process::{ManagedProcess, ProcessAction, ProcessManager};

/// Default timeout for `wait_for_visual_change` (5 s).
const DEFAULT_WAIT_TIMEOUT_MS: u64 = 5_000;
/// Hard maximum timeout for `wait_for_visual_change` (30 s).
const MAX_WAIT_TIMEOUT_MS: u64 = 30_000;
/// Default minimum pixel-delta percentage for `wait_for_visual_change`.
const DEFAULT_MIN_DIFF_PCT: f64 = 0.5;
/// Conservative minimum polling interval (ms) so polling never trips the default
/// 10 actions/sec rate limiter.
const MIN_POLL_INTERVAL_MS: u64 = 150;
/// Upper bound on exponential backoff when the bridge returns `RateLimited`.
const MAX_RATE_LIMIT_BACKOFF_MS: u64 = 2_000;
/// Maximum number of log entries returned by `dev_logs`.
const MAX_DEV_LOGS_LIMIT: usize = 500;
/// Maximum number of audit entries returned by `agent_control(audit_tail)`.
const MAX_AUDIT_TAIL_LIMIT: usize = 64;

/// Computes a conservative polling interval that leaves headroom below the
/// effective `max_actions_per_sec` guard limit.
pub fn poll_interval_for_rate_limit(max_actions_per_sec: Option<u32>) -> Duration {
    let rate = max_actions_per_sec.unwrap_or(10).max(1);
    let spaced_ms = ((1_000.0 / f64::from(rate)) * 1.5).ceil() as u64;
    Duration::from_millis(spaced_ms.max(MIN_POLL_INTERVAL_MS))
}

/// Dual-mode MCP server handler wrapping a shared localhost IPC client.
#[derive(Clone)]
pub struct RubylightMcpServer {
    ipc: Arc<McpIpcClient>,
    dev_enabled: bool,
    last_frame: Arc<Mutex<Option<Arc<DecodedFrame>>>>,
    process_manager: Arc<ProcessManager>,
    max_actions_per_sec: Arc<Mutex<Option<u32>>>,
    bridge_capabilities: Arc<Mutex<Vec<String>>>,
    tool_router: ToolRouter<Self>,
}

impl RubylightMcpServer {
    /// Creates a new MCP server handler with an empty (manifest-less) process manager.
    ///
    /// When `dev_enabled` is `false`, ONLY the 9 Computer Use tools are added
    /// to the router (zero `dev_*` tools are registered, listed, or callable).
    pub fn new(ipc: Arc<McpIpcClient>, dev_enabled: bool) -> Self {
        Self::new_with_process_manager(ipc, dev_enabled, Arc::new(ProcessManager::new(None)))
    }

    /// Creates a new MCP server handler using a caller-supplied [`ProcessManager`]
    /// (for `--manifest` and owned child lifecycle verification).
    pub fn new_with_process_manager(
        ipc: Arc<McpIpcClient>,
        dev_enabled: bool,
        process_manager: Arc<ProcessManager>,
    ) -> Self {
        let tool_router = if dev_enabled {
            Self::computer_use_router() + Self::dev_router()
        } else {
            Self::computer_use_router()
        };
        Self {
            ipc,
            dev_enabled,
            last_frame: Arc::new(Mutex::new(None)),
            process_manager,
            max_actions_per_sec: Arc::new(Mutex::new(None)),
            bridge_capabilities: Arc::new(Mutex::new(Vec::new())),
            tool_router,
        }
    }

    /// Returns the list of currently registered tool names.
    pub fn registered_tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect()
    }

    async fn cache_bridge_metadata(&self, raw_status: &Value) {
        if let Some(rate) = extract_max_actions_per_sec(raw_status) {
            *self.max_actions_per_sec.lock().await = Some(rate);
        }
        if let Some(caps) = extract_bridge_capabilities(raw_status) {
            *self.bridge_capabilities.lock().await = caps;
        }
    }

    async fn refresh_rate_limit_budget(&self) -> Option<u32> {
        if let Ok((McpResult::SessionStatus(_), raw)) = self
            .ipc
            .call_with_raw(McpProfile::ComputerUse, McpOp::SessionStatus)
            .await
        {
            self.cache_bridge_metadata(&raw).await;
        }
        *self.max_actions_per_sec.lock().await
    }

    async fn capture_bounded_frame(
        &self,
        crop: Option<CaptureCrop>,
        max_width: Option<u32>,
        format: Option<WireCaptureFormat>,
        raw_rgba: bool,
    ) -> Result<(FrameCaptureResult, u64, u64), McpClientError> {
        // Request PNG directly over local IPC unless the bridge explicitly advertises
        // native WebP/JPEG encoding in `bridge_info.capabilities`. This guarantees a
        // single IPC capture call and avoids burning two rate-limit actions when a
        // bridge rejects WebP after accounting for the request.
        let wire_format = if raw_rgba {
            None
        } else {
            let caps = self.bridge_capabilities.lock().await.clone();
            select_ipc_capture_format(format, &caps)
        };

        let (result, raw) = self
            .ipc
            .call_with_raw(
                McpProfile::ComputerUse,
                McpOp::ScreenCapture {
                    crop,
                    max_width,
                    max_height: None,
                    format: wire_format,
                    quality: None,
                    raw_rgba,
                },
            )
            .await?;

        let McpResult::ScreenCapture(capture) = result else {
            return Err(McpClientError::Protocol(
                "unexpected IPC response variant for screen_capture".to_owned(),
            ));
        };

        let frame_seq = raw
            .get("frame_seq")
            .and_then(Value::as_u64)
            .unwrap_or(capture.seq);
        let timestamp_ms = raw
            .get("timestamp_ms")
            .and_then(Value::as_u64)
            .filter(|&t| t > 0)
            .unwrap_or_else(current_unix_ms);

        Ok((capture, frame_seq, timestamp_ms))
    }

    async fn capture_decoded_frame(
        &self,
        crop: Option<CaptureCrop>,
        max_width: Option<u32>,
        format: Option<WireCaptureFormat>,
    ) -> Result<(FrameCaptureResult, Arc<DecodedFrame>, u64), McpClientError> {
        let (capture, frame_seq, timestamp_ms) = self
            .capture_bounded_frame(crop, max_width, format, false)
            .await?;
        let decoded = Arc::new(
            decode_capture_to_rgba_with_meta(&capture, timestamp_ms, crop, max_width)
                .map_err(McpClientError::Protocol)?,
        );
        *self.last_frame.lock().await = Some(Arc::clone(&decoded));
        Ok((capture, decoded, frame_seq))
    }
}

fn extract_bridge_capabilities(raw_status: &Value) -> Option<Vec<String>> {
    raw_status
        .pointer("/bridge_info/capabilities")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn select_ipc_capture_format(
    requested: Option<WireCaptureFormat>,
    capabilities: &[String],
) -> Option<WireCaptureFormat> {
    match requested {
        None | Some(WireCaptureFormat::Png) => Some(WireCaptureFormat::Png),
        Some(WireCaptureFormat::Webp) => {
            if capabilities.iter().any(|c| c == "capture_webp") {
                Some(WireCaptureFormat::Webp)
            } else {
                Some(WireCaptureFormat::Png)
            }
        }
        Some(WireCaptureFormat::Jpeg) => {
            if capabilities.iter().any(|c| c == "capture_jpeg") {
                Some(WireCaptureFormat::Jpeg)
            } else {
                Some(WireCaptureFormat::Png)
            }
        }
    }
}

fn extract_max_actions_per_sec(raw_status: &Value) -> Option<u32> {
    raw_status
        .pointer("/bridge_info/effective_guard_config/max_actions_per_sec")
        .or_else(|| raw_status.pointer("/effective_guard_config/max_actions_per_sec"))
        .or_else(|| raw_status.get("max_actions_per_sec"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
}

fn extract_dotted_value<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for seg in path.split('.').filter(|s| !s.is_empty()) {
        current = current.get(seg)?;
    }
    Some(current)
}

fn matches_expected_hash(expected: &str, sha256_hash: &str, frame_hash: u64) -> bool {
    let norm = expected.trim().to_ascii_lowercase();
    if norm == sha256_hash.to_ascii_lowercase() {
        return true;
    }
    if norm == frame_hash.to_string() {
        return true;
    }
    if let Some(hex_part) = norm.strip_prefix("0x")
        && let Ok(parsed) = u64::from_str_radix(hex_part, 16)
    {
        return parsed == frame_hash;
    }
    false
}

fn align_cached_baseline(
    cached: &Arc<DecodedFrame>,
    target_w: u32,
    target_h: u32,
    region: Option<CaptureCrop>,
    max_width: Option<u32>,
) -> Option<Arc<DecodedFrame>> {
    if cached.image.width() == target_w
        && cached.image.height() == target_h
        && cached.crop == region
        && cached.max_width == max_width
    {
        return Some(Arc::clone(cached));
    }
    // Only crop or resize from an uncropped, unscaled full frame so `region`
    // coordinates always match the cached pixel grid.
    if cached.crop.is_some() || cached.max_width.is_some() {
        return None;
    }
    let local_crop = effective_diff_region(cached.image.width(), cached.image.height(), region);
    if let Ok(adjusted) = crop_and_resize(&cached.image, local_crop, max_width)
        && adjusted.width() == target_w
        && adjusted.height() == target_h
    {
        return Some(Arc::new(DecodedFrame {
            image: adjusted,
            frame_hash: cached.frame_hash,
            seq: cached.seq,
            timestamp_ms: cached.timestamp_ms,
            crop: region,
            max_width,
        }));
    }
    None
}

fn effective_diff_region(
    img_w: u32,
    img_h: u32,
    requested: Option<CaptureCrop>,
) -> Option<CaptureCrop> {
    let rect = requested?;
    // If the bridge already cropped to the requested region, diff the full returned frame.
    if img_w == rect.width && img_h == rect.height {
        return None;
    }
    let end_x = rect.x.checked_add(rect.width)?;
    let end_y = rect.y.checked_add(rect.height)?;
    if end_x <= img_w && end_y <= img_h {
        Some(rect)
    } else {
        None
    }
}

/// Supported image output formats for frame capture tools.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    /// Lossless WebP (default).
    #[default]
    Webp,
    /// Lossy JPEG (quality 85).
    Jpeg,
    /// Lossless PNG.
    Png,
}

impl From<ImageFormat> for WireCaptureFormat {
    fn from(value: ImageFormat) -> Self {
        match value {
            ImageFormat::Webp => Self::Webp,
            ImageFormat::Jpeg => Self::Jpeg,
            ImageFormat::Png => Self::Png,
        }
    }
}

/// Sub-rectangle in physical stream pixels.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
pub struct RegionRect {
    /// Left offset in stream pixels.
    pub x: u32,
    /// Top offset in stream pixels.
    pub y: u32,
    /// Width in stream pixels (must be > 0).
    pub width: u32,
    /// Height in stream pixels (must be > 0).
    pub height: u32,
}

impl From<RegionRect> for CaptureCrop {
    fn from(r: RegionRect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

/// Parameters for `screen_capture`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct ScreenCaptureParams {
    /// Optional aspect-preserving maximum output width in pixels.
    pub max_width: Option<u32>,
    /// Output image format (`webp`, `jpeg`, or `png`). Defaults to `webp`.
    pub format: Option<ImageFormat>,
    /// Optional crop rectangle in physical stream pixels.
    pub crop: Option<RegionRect>,
}

/// Parameters for `wait_for_visual_change`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct WaitForVisualChangeParams {
    /// Optional frame hash returned by a previous `screen_capture` or wait call.
    pub since_hash: Option<u64>,
    /// Maximum wait duration in milliseconds (default 5000, capped at 30000).
    pub timeout_ms: Option<u64>,
    /// Minimum percentage of changed pixels (`0.0..=100.0`, default 0.5).
    pub min_diff_pct: Option<f64>,
    /// Optional region in stream pixels to inspect for changes.
    pub region: Option<RegionRect>,
    /// Output image format when returning an updated frame (`webp` default).
    pub format: Option<ImageFormat>,
    /// Optional aspect-preserving maximum width for the returned image.
    pub max_width: Option<u32>,
}

/// Supported mouse action kinds.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseActionKindParam {
    Move,
    Click,
    DoubleClick,
    RightClick,
    Down,
    Up,
    Drag,
    Scroll,
}

impl From<MouseActionKindParam> for WireMouseActionKind {
    fn from(kind: MouseActionKindParam) -> Self {
        match kind {
            MouseActionKindParam::Move => Self::Move,
            MouseActionKindParam::Click => Self::Click,
            MouseActionKindParam::DoubleClick => Self::DoubleClick,
            MouseActionKindParam::RightClick => Self::RightClick,
            MouseActionKindParam::Down => Self::Down,
            MouseActionKindParam::Up => Self::Up,
            MouseActionKindParam::Drag => Self::Drag,
            MouseActionKindParam::Scroll => Self::Scroll,
        }
    }
}

/// Supported mouse button identifiers.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseButtonParam {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl From<MouseButtonParam> for WireMouseButton {
    fn from(btn: MouseButtonParam) -> Self {
        match btn {
            MouseButtonParam::Left => Self::Left,
            MouseButtonParam::Right => Self::Right,
            MouseButtonParam::Middle => Self::Middle,
            MouseButtonParam::X1 => Self::X1,
            MouseButtonParam::X2 => Self::X2,
        }
    }
}

/// Parameters for `mouse_action`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct MouseActionParams {
    /// Mouse action to perform (also accepts `"action"` as an alias).
    #[serde(alias = "action")]
    pub kind: MouseActionKindParam,
    /// Logical X coordinate (mapped and bounds-checked via `DisplayGeometry::logical_to_stream`).
    pub x: Option<f64>,
    /// Logical Y coordinate (mapped and bounds-checked via `DisplayGeometry::logical_to_stream`).
    pub y: Option<f64>,
    /// Target logical X coordinate for `drag`.
    pub to_x: Option<f64>,
    /// Target logical Y coordinate for `drag`.
    pub to_y: Option<f64>,
    /// Pointer button (defaults to left for click/down/up/drag, right for right_click).
    pub button: Option<MouseButtonParam>,
    /// Horizontal scroll delta.
    #[serde(default)]
    pub scroll_x: i32,
    /// Vertical scroll delta.
    #[serde(default)]
    pub scroll_y: i32,
}

/// Parameters for `keyboard_type`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct KeyboardTypeParams {
    /// Unicode text to type over the reliable control channel.
    pub text: String,
}

/// Parameters for `keyboard_hotkey`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct KeyboardHotkeyParams {
    /// Ordered key chord names, e.g. `["Ctrl", "C"]` or `["Alt", "Tab"]`.
    pub keys: Vec<String>,
}

/// Parameters for `clipboard_set`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ClipboardSetParams {
    /// Plain-text value to write to the remote clipboard.
    pub text: String,
}

/// Supported `agent_control` actions exposed to MCP callers.
///
/// Human-only actions (`ApproveSession`, `DenySession`, `ResetKillSwitch`) are
/// intentionally NOT exposed as agent tools.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentControlActionParam {
    RequestControl,
    ReleaseControl,
    SelectSpectatorDisplay,
    PauseForHuman,
    Status,
    AuditTail,
}

impl From<AgentControlActionParam> for WireAgentControlAction {
    fn from(action: AgentControlActionParam) -> Self {
        match action {
            AgentControlActionParam::RequestControl => Self::RequestControl,
            AgentControlActionParam::ReleaseControl => Self::ReleaseControl,
            AgentControlActionParam::SelectSpectatorDisplay => Self::SelectSpectatorDisplay,
            AgentControlActionParam::PauseForHuman => Self::PauseForHuman,
            AgentControlActionParam::Status => Self::Status,
            AgentControlActionParam::AuditTail => Self::AuditTail,
        }
    }
}

/// Parameters for `agent_control`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct AgentControlParams {
    /// Safety/lease control action to perform.
    pub action: AgentControlActionParam,
    /// Optional human-readable reason (shown in session approval UI and audit log).
    pub reason: Option<String>,
    /// Maximum number of entries to return for `audit_tail` (capped at 64).
    pub limit: Option<usize>,
}

/// Supported `dev_process` actions.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProcessActionParam {
    Status,
    Launch,
    Stop,
    Restart,
    ForceKill,
}

impl From<ProcessActionParam> for ProcessAction {
    fn from(action: ProcessActionParam) -> Self {
        match action {
            ProcessActionParam::Status => Self::Status,
            ProcessActionParam::Launch => Self::Launch,
            ProcessActionParam::Stop => Self::Stop,
            ProcessActionParam::Restart => Self::Restart,
            ProcessActionParam::ForceKill => Self::ForceKill,
        }
    }
}

/// Parameters for `dev_process`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct DevProcessParams {
    /// Allowlisted target process name (`butterpollo` or `nightjar`).
    pub process: String,
    /// Lifecycle action to perform.
    pub action: ProcessActionParam,
}

/// Parameters for `dev_logs`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct DevLogsParams {
    /// Optional minimum log level (`trace`, `debug`, `info`, `warn`, `error`).
    pub level: Option<String>,
    /// Optional target prefix filter.
    pub target_prefix: Option<String>,
    /// Maximum log entries to return (default 100, capped at 500).
    pub limit: Option<usize>,
}

/// Supported `dev_config` actions.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DevConfigActionParam {
    Get,
    Diff,
    Patch,
    SwitchProfile,
    VerifyMigration,
}

impl From<DevConfigActionParam> for WireDevConfigAction {
    fn from(action: DevConfigActionParam) -> Self {
        match action {
            DevConfigActionParam::Get => Self::Get,
            DevConfigActionParam::Diff => Self::Diff,
            DevConfigActionParam::Patch => Self::Patch,
            DevConfigActionParam::SwitchProfile => Self::SwitchProfile,
            DevConfigActionParam::VerifyMigration => Self::VerifyMigration,
        }
    }
}

/// Parameters for `dev_config`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct DevConfigParams {
    /// Configuration operation.
    pub action: DevConfigActionParam,
    /// Configuration key (for `get`/`patch`).
    pub key: Option<String>,
    /// JSON value string (for `patch`).
    pub value_json: Option<String>,
    /// Target profile name (`gaming` or `workstation`) for `switch_profile`.
    pub profile: Option<String>,
}

/// Supported `dev_fault_inject` fault kinds.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DevFaultKindParam {
    IdrRequest,
    PacketLossPct,
    JitterMs,
    BandwidthCapKbps,
    DisconnectReconnect,
    ClearAll,
}

impl From<DevFaultKindParam> for WireDevFaultKind {
    fn from(kind: DevFaultKindParam) -> Self {
        match kind {
            DevFaultKindParam::IdrRequest => Self::IdrRequest,
            DevFaultKindParam::PacketLossPct => Self::PacketLossPct,
            DevFaultKindParam::JitterMs => Self::JitterMs,
            DevFaultKindParam::BandwidthCapKbps => Self::BandwidthCapKbps,
            DevFaultKindParam::DisconnectReconnect => Self::DisconnectReconnect,
            DevFaultKindParam::ClearAll => Self::ClearAll,
        }
    }
}

/// Parameters for `dev_fault_inject`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct DevFaultInjectParams {
    /// Synthetic fault kind to inject or clear.
    pub kind: DevFaultKindParam,
    /// Optional numeric parameter (e.g. packet loss %, jitter ms, bitrate cap kbps).
    pub value: Option<f64>,
    /// Optional duration in milliseconds.
    pub duration_ms: Option<u64>,
}

/// Parameters for `dev_wait_for_state`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct DevWaitForStateParams {
    /// Dotted field path inside `session_status` JSON (e.g. `"streaming"`, `"agent_state"`, `"geometry.stream_width"`).
    pub field: String,
    /// Expected JSON value for `field`.
    pub equals: Value,
    /// Maximum wait duration in milliseconds (default 5000, capped at 30000).
    pub timeout_ms: Option<u64>,
    /// Optional polling interval in milliseconds (clamped to >= 150 ms and rate budget).
    pub poll_interval_ms: Option<u64>,
}

/// Parameters for `dev_assert_frame`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct DevAssertFrameParams {
    /// Optional crop rectangle in physical stream pixels.
    pub crop: Option<RegionRect>,
    /// Optional aspect-preserving maximum width in pixels.
    pub max_width: Option<u32>,
    /// Output image format requested from the bridge (`webp`, `jpeg`, or `png`).
    pub format: Option<ImageFormat>,
    /// Require the captured frame to be non-blank (default `true`).
    pub expect_non_blank: Option<bool>,
    /// Optional expected frame width in pixels.
    pub expect_width: Option<u32>,
    /// Optional expected frame height in pixels.
    pub expect_height: Option<u32>,
    /// Optional expected hash (`sha256_hash` hex or `frame_hash` decimal/`0x` hex).
    pub expect_hash_eq: Option<String>,
    /// Optional hash that must differ from the captured frame.
    pub expect_hash_ne: Option<String>,
}

#[tool_router(router = computer_use_router)]
impl RubylightMcpServer {
    /// Inspects active session mode, virtual display dimensions, DPI scale,
    /// agent control state, human-override cooldown, and held inputs.
    #[tool(
        name = "session_status",
        description = "Returns active streaming mode, virtual display dimensions and DPI scale, agent control state, human-override cooldown, and held keys/buttons."
    )]
    async fn session_status(&self) -> Result<CallToolResult, ErrorData> {
        match self
            .ipc
            .call_with_raw(McpProfile::ComputerUse, McpOp::SessionStatus)
            .await
        {
            Ok((McpResult::SessionStatus(status), raw)) => {
                self.cache_bridge_metadata(&raw).await;
                json_ok(&status)
            }
            Ok(_) => tool_err("unexpected IPC response variant for session_status"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Captures the active screen frame, forwarding crop/max_width/format down
    /// to the bridge, accepting pre-encoded compressed payloads directly when
    /// compatible, and returning MCP `ImageContent` plus geometry/hash metadata.
    #[tool(
        name = "screen_capture",
        description = "Captures the current screen frame with optional crop and max_width downscale, returning ImageContent and exact display geometry/DPI/hash metadata."
    )]
    async fn screen_capture(
        &self,
        Parameters(params): Parameters<ScreenCaptureParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let format: WireCaptureFormat = params.format.unwrap_or_default().into();
        let crop = params.crop.map(CaptureCrop::from);
        let (mut capture, frame_seq, timestamp_ms) = match self
            .capture_bounded_frame(crop, params.max_width, Some(format), false)
            .await
        {
            Ok(triple) => triple,
            Err(err) => return tool_err(err.to_string()),
        };

        // Fast path: accept pre-encoded compressed payload directly when format and bounds match.
        let bridge_matches_size = match (crop, params.max_width) {
            (Some(c), Some(mw)) => capture.width <= mw.min(c.width) && capture.height <= c.height,
            (Some(c), None) => capture.width == c.width && capture.height == c.height,
            (None, Some(mw)) => capture.width <= mw,
            (None, None) => true,
        };
        if bridge_matches_size
            && let Some((pre_enc, raw_bytes)) = take_capture_encoded_payload(&mut capture, format)
        {
            if let Ok(decoded) = decode_encoded_bytes_to_rgba_with_ts(
                &raw_bytes,
                capture.frame_hash,
                capture.seq,
                timestamp_ms,
                crop,
                params.max_width,
            ) {
                *self.last_frame.lock().await = Some(Arc::new(decoded));
            }
            let meta = serde_json::json!({
                "width": pre_enc.width,
                "height": pre_enc.height,
                "logical_width": capture.geometry.logical_width,
                "logical_height": capture.geometry.logical_height,
                "dpi_scale": capture.geometry.dpi_scale,
                "display_id": capture.geometry.display_id,
                "spectator_isolated": capture.geometry.spectator_isolated,
                "seq": capture.seq,
                "frame_seq": frame_seq,
                "timestamp_ms": timestamp_ms,
                "frame_hash": capture.frame_hash,
                "sha256_hash": pre_enc.sha256_hash,
                "format": pre_enc.format,
            });
            let meta_text = serde_json::to_string(&meta)
                .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
            return Ok(CallToolResult::success(vec![
                ContentBlock::image(pre_enc.base64_data, pre_enc.mime_type),
                ContentBlock::text(meta_text),
            ]));
        }

        let decoded = match decode_capture_to_rgba_with_meta(
            &capture,
            timestamp_ms,
            crop,
            params.max_width,
        ) {
            Ok(d) => Arc::new(d),
            Err(msg) => return tool_err(msg),
        };
        *self.last_frame.lock().await = Some(Arc::clone(&decoded));

        let local_crop = effective_diff_region(decoded.image.width(), decoded.image.height(), crop);
        let processed = match crop_and_resize_cow(&decoded.image, local_crop, params.max_width) {
            Ok(img) => img,
            Err(msg) => return tool_err(msg),
        };
        let encoded = match encode_image(&processed, format) {
            Ok(enc) => enc,
            Err(msg) => return tool_err(msg),
        };

        let meta = serde_json::json!({
            "width": encoded.width,
            "height": encoded.height,
            "logical_width": capture.geometry.logical_width,
            "logical_height": capture.geometry.logical_height,
            "dpi_scale": capture.geometry.dpi_scale,
            "display_id": capture.geometry.display_id,
            "spectator_isolated": capture.geometry.spectator_isolated,
            "seq": capture.seq,
            "frame_seq": frame_seq,
            "timestamp_ms": timestamp_ms,
            "frame_hash": capture.frame_hash,
            "sha256_hash": encoded.sha256_hash,
            "format": encoded.format,
        });
        let meta_text = serde_json::to_string(&meta)
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        Ok(CallToolResult::success(vec![
            ContentBlock::image(encoded.base64_data, encoded.mime_type),
            ContentBlock::text(meta_text),
        ]))
    }

    /// Polls screen frames respecting the effective rate limit until pixel delta
    /// exceeds `min_diff_pct` inside optional `region`, or until `timeout_ms` expires.
    ///
    /// Never fabricates `diff_pct: 100.0` when no cached baseline frame exists.
    #[tool(
        name = "wait_for_visual_change",
        description = "Waits for a visual pixel change inside an optional region, respecting rate limits and never fabricating diff_pct without a cached baseline."
    )]
    async fn wait_for_visual_change(
        &self,
        Parameters(params): Parameters<WaitForVisualChangeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let timeout_ms = params
            .timeout_ms
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .min(MAX_WAIT_TIMEOUT_MS);
        let min_diff_pct = params.min_diff_pct.unwrap_or(DEFAULT_MIN_DIFF_PCT);
        if !min_diff_pct.is_finite() || !(0.0..=100.0).contains(&min_diff_pct) {
            return Err(ErrorData::invalid_params(
                "min_diff_pct must be a finite number in [0.0, 100.0]",
                None,
            ));
        }

        let region = params.region.map(CaptureCrop::from);
        let format: WireCaptureFormat = params.format.unwrap_or_default().into();
        let rate_limit = self.refresh_rate_limit_budget().await;
        let base_poll_interval = poll_interval_for_rate_limit(rate_limit);
        let mut current_backoff = base_poll_interval;

        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);

        let cached_baseline = match params.since_hash {
            Some(target_hash) => {
                let guard = self.last_frame.lock().await;
                guard
                    .as_ref()
                    .filter(|f| f.frame_hash == target_hash)
                    .map(Arc::clone)
            }
            None => None,
        };

        let (initial_capture, initial_decoded, initial_seq) = loop {
            match self
                .capture_decoded_frame(region, params.max_width, Some(format))
                .await
            {
                Ok(triple) => {
                    current_backoff = base_poll_interval;
                    break triple;
                }
                Err(err) if err.is_rate_limited() => {
                    if Instant::now() >= deadline {
                        return tool_err(err.to_string());
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    tokio::time::sleep(current_backoff.min(remaining)).await;
                    let next_ms = (current_backoff.as_millis() as u64)
                        .saturating_mul(2)
                        .min(MAX_RATE_LIMIT_BACKOFF_MS);
                    current_backoff = Duration::from_millis(next_ms);
                }
                Err(err) => return tool_err(err.to_string()),
            }
        };

        let aligned_cached = cached_baseline.as_ref().and_then(|cached| {
            align_cached_baseline(
                cached,
                initial_decoded.image.width(),
                initial_decoded.image.height(),
                region,
                params.max_width,
            )
        });

        let baseline = if let Some(cached) = aligned_cached {
            let eff_region = effective_diff_region(
                initial_decoded.image.width(),
                initial_decoded.image.height(),
                region,
            );
            let diff = match pixel_diff_pct(&cached.image, &initial_decoded.image, eff_region) {
                Ok(d) => d,
                Err(msg) => return tool_err(msg),
            };
            if diff >= min_diff_pct {
                return build_change_result(ChangeResponse {
                    changed: true,
                    baseline_available: true,
                    diff_pct: Some(diff),
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    frame_hash: initial_capture.frame_hash,
                    frame_seq: initial_seq,
                    timestamp_ms: initial_decoded.timestamp_ms,
                    decoded: &initial_decoded,
                    region,
                    max_width: params.max_width,
                    format,
                    note: None,
                });
            }
            cached
        } else if let Some(since_hash) = params.since_hash {
            if initial_capture.frame_hash == since_hash {
                // Hash matches the caller's baseline: adopt the freshly decoded pixels
                // and keep polling until a change arrives or timeout_ms expires.
                Arc::clone(&initial_decoded)
            } else {
                // Honest baseline: never fabricate diff_pct: 100.0 when no baseline pixels exist.
                return build_change_result(ChangeResponse {
                    changed: true,
                    baseline_available: false,
                    diff_pct: None,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    frame_hash: initial_capture.frame_hash,
                    frame_seq: initial_seq,
                    timestamp_ms: initial_decoded.timestamp_ms,
                    decoded: &initial_decoded,
                    region,
                    max_width: params.max_width,
                    format,
                    note: Some(
                        "uncached baseline hash; returning fresh frame without fabricated diff_pct",
                    ),
                });
            }
        } else {
            Arc::clone(&initial_decoded)
        };

        let mut last_diff = 0.0;
        let mut last_hash = initial_capture.frame_hash;
        let mut last_seq = initial_seq;
        let mut last_ts = initial_decoded.timestamp_ms;

        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(current_backoff.min(remaining)).await;
            if Instant::now() >= deadline {
                break;
            }

            let (capture, decoded, frame_seq) = match self
                .capture_decoded_frame(region, params.max_width, Some(format))
                .await
            {
                Ok(triple) => {
                    current_backoff = base_poll_interval;
                    triple
                }
                Err(err) if err.is_rate_limited() => {
                    let next_ms = (current_backoff.as_millis() as u64)
                        .saturating_mul(2)
                        .min(MAX_RATE_LIMIT_BACKOFF_MS);
                    current_backoff = Duration::from_millis(next_ms);
                    continue;
                }
                Err(err) => return tool_err(err.to_string()),
            };
            let eff_region =
                effective_diff_region(decoded.image.width(), decoded.image.height(), region);
            let diff = match pixel_diff_pct(&baseline.image, &decoded.image, eff_region) {
                Ok(d) => d,
                Err(msg) => return tool_err(msg),
            };
            last_diff = diff;
            last_hash = capture.frame_hash;
            last_seq = frame_seq;
            last_ts = decoded.timestamp_ms;
            if diff >= min_diff_pct {
                return build_change_result(ChangeResponse {
                    changed: true,
                    baseline_available: true,
                    diff_pct: Some(diff),
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    frame_hash: capture.frame_hash,
                    frame_seq,
                    timestamp_ms: decoded.timestamp_ms,
                    decoded: &decoded,
                    region,
                    max_width: params.max_width,
                    format,
                    note: None,
                });
            }
        }

        let summary = serde_json::json!({
            "changed": false,
            "baseline_available": true,
            "diff_pct": last_diff,
            "elapsed_ms": start.elapsed().as_millis() as u64,
            "frame_seq": last_seq,
            "timestamp_ms": last_ts,
            "frame_hash": last_hash,
        });
        json_ok(&summary)
    }

    /// Sends a pointer action after validating and mapping logical coordinates
    /// via `DisplayGeometry::logical_to_stream`.
    #[tool(
        name = "mouse_action",
        description = "Performs move, click, double_click, right_click, down, up, drag, or scroll using logical coordinates validated via DisplayGeometry::logical_to_stream."
    )]
    async fn mouse_action(
        &self,
        Parameters(params): Parameters<MouseActionParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let status = match self
            .ipc
            .call(McpProfile::ComputerUse, McpOp::SessionStatus)
            .await
        {
            Ok(McpResult::SessionStatus(status)) => status,
            Ok(_) => return tool_err("unexpected IPC response variant for session_status"),
            Err(err) => return tool_err(err.to_string()),
        };

        let mapped_start = match (params.x, params.y) {
            (Some(x), Some(y)) => match status.geometry.logical_to_stream(x, y) {
                Ok(px) => Some(px),
                Err(msg) => return tool_err(format!("invalid mouse coordinates: {msg}")),
            },
            (None, None) => {
                if matches!(params.kind, MouseActionKindParam::Scroll) {
                    None
                } else {
                    return Err(ErrorData::invalid_params(
                        "x and y are required for non-scroll mouse actions",
                        None,
                    ));
                }
            }
            _ => {
                return Err(ErrorData::invalid_params(
                    "x and y must both be provided or both omitted",
                    None,
                ));
            }
        };

        let mapped_end = match (params.to_x, params.to_y) {
            (Some(tx), Some(ty)) => match status.geometry.logical_to_stream(tx, ty) {
                Ok(px) => Some(px),
                Err(msg) => return tool_err(format!("invalid drag target coordinates: {msg}")),
            },
            (None, None) => {
                if matches!(params.kind, MouseActionKindParam::Drag) {
                    return Err(ErrorData::invalid_params(
                        "to_x and to_y are required for drag actions",
                        None,
                    ));
                }
                None
            }
            _ => {
                return Err(ErrorData::invalid_params(
                    "to_x and to_y must both be provided or both omitted",
                    None,
                ));
            }
        };

        let req = MouseActionReq {
            kind: params.kind.into(),
            x: params.x,
            y: params.y,
            to_x: params.to_x,
            to_y: params.to_y,
            button: params.button.map(WireMouseButton::from),
            scroll_x: params.scroll_x,
            scroll_y: params.scroll_y,
        };

        match self
            .ipc
            .call(McpProfile::ComputerUse, McpOp::MouseAction(req))
            .await
        {
            Ok(McpResult::Ack { detail }) => {
                let payload = serde_json::json!({
                    "ok": true,
                    "kind": params.kind,
                    "stream": mapped_start.map(|(x, y)| serde_json::json!({ "x": x, "y": y })),
                    "stream_to": mapped_end.map(|(x, y)| serde_json::json!({ "x": x, "y": y })),
                    "dpi_scale": status.geometry.dpi_scale,
                    "detail": detail,
                });
                json_ok(&payload)
            }
            Ok(_) => tool_err("unexpected IPC response variant for mouse_action"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Sends Unicode text input over the reliable control channel.
    #[tool(
        name = "keyboard_type",
        description = "Types Unicode text over the reliable control channel (requires active approved agent control lease)."
    )]
    async fn keyboard_type(
        &self,
        Parameters(params): Parameters<KeyboardTypeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if params.text.is_empty() {
            return Err(ErrorData::invalid_params("text must be non-empty", None));
        }
        match self
            .ipc
            .call(
                McpProfile::ComputerUse,
                McpOp::KeyboardType { text: params.text },
            )
            .await
        {
            Ok(McpResult::Ack { detail }) => json_ok(&serde_json::json!({
                "ok": true,
                "detail": detail,
            })),
            Ok(_) => tool_err("unexpected IPC response variant for keyboard_type"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Sends a keyboard chord with guaranteed modifier-release tracking on the bridge.
    #[tool(
        name = "keyboard_hotkey",
        description = "Presses and releases a keyboard chord (e.g. [\"Ctrl\", \"C\"]) with guaranteed modifier-release tracking."
    )]
    async fn keyboard_hotkey(
        &self,
        Parameters(params): Parameters<KeyboardHotkeyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if params.keys.is_empty() || params.keys.iter().any(|k| k.trim().is_empty()) {
            return Err(ErrorData::invalid_params(
                "keys must contain at least one non-empty key name",
                None,
            ));
        }
        match self
            .ipc
            .call(
                McpProfile::ComputerUse,
                McpOp::KeyboardHotkey { keys: params.keys },
            )
            .await
        {
            Ok(McpResult::Ack { detail }) => json_ok(&serde_json::json!({
                "ok": true,
                "detail": detail,
            })),
            Ok(_) => tool_err("unexpected IPC response variant for keyboard_hotkey"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Reads plain text from the remote clipboard (contents are redacted in audit logs).
    #[tool(
        name = "clipboard_get",
        description = "Reads the current clipboard text (redacted in safety audit logs)."
    )]
    async fn clipboard_get(&self) -> Result<CallToolResult, ErrorData> {
        match self
            .ipc
            .call(McpProfile::ComputerUse, McpOp::ClipboardGet)
            .await
        {
            Ok(McpResult::Clipboard { text }) => json_ok(&serde_json::json!({ "text": text })),
            Ok(_) => tool_err("unexpected IPC response variant for clipboard_get"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Writes plain text to the remote clipboard (contents are redacted in audit logs).
    #[tool(
        name = "clipboard_set",
        description = "Writes plain text to the remote clipboard (value is redacted in safety audit logs)."
    )]
    async fn clipboard_set(
        &self,
        Parameters(params): Parameters<ClipboardSetParams>,
    ) -> Result<CallToolResult, ErrorData> {
        match self
            .ipc
            .call(
                McpProfile::ComputerUse,
                McpOp::ClipboardSet { text: params.text },
            )
            .await
        {
            Ok(McpResult::Ack { detail }) => json_ok(&serde_json::json!({
                "ok": true,
                "detail": detail,
            })),
            Ok(_) => tool_err("unexpected IPC response variant for clipboard_set"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Manages agent control leases, spectator display selection, human pause,
    /// status, and redacted audit tailing.
    #[tool(
        name = "agent_control",
        description = "Manages agent control lease: request_control, release_control, select_spectator_display, pause_for_human, status, or audit_tail."
    )]
    async fn agent_control(
        &self,
        Parameters(params): Parameters<AgentControlParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let limit = params.limit.map(|n| n.min(MAX_AUDIT_TAIL_LIMIT));
        match self
            .ipc
            .call(
                McpProfile::ComputerUse,
                McpOp::AgentControl {
                    action: params.action.into(),
                    reason: params.reason,
                    limit,
                },
            )
            .await
        {
            Ok(McpResult::AgentControl {
                state,
                hud,
                audit,
                spectator_display_id,
                detail,
            }) => json_ok(&serde_json::json!({
                "state": state,
                "hud": hud,
                "audit": audit,
                "spectator_display_id": spectator_display_id,
                "detail": detail,
            })),
            Ok(_) => tool_err("unexpected IPC response variant for agent_control"),
            Err(err) => tool_err(err.to_string()),
        }
    }
}

#[tool_router(router = dev_router)]
impl RubylightMcpServer {
    /// Manages allowlisted, ownership-verified `butterpollo` / `nightjar` processes only (no shell).
    #[tool(
        name = "dev_process",
        description = "DEV ONLY: status, launch, stop, restart, or force_kill allowlisted butterpollo or nightjar processes (refuses to stop unowned processes)."
    )]
    async fn dev_process(
        &self,
        Parameters(params): Parameters<DevProcessParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let target = match ManagedProcess::parse_allowlisted(&params.process) {
            Ok(p) => p,
            Err(msg) => return tool_err(msg),
        };
        match self
            .process_manager
            .execute(target, params.action.into())
            .await
        {
            Ok(res) => json_ok(&res),
            Err(msg) => tool_err(msg),
        }
    }

    /// Reads a lock-free pipeline telemetry snapshot (`TelemetrySnapshot`).
    #[tool(
        name = "dev_telemetry",
        description = "DEV ONLY: returns a lock-free streaming pipeline TelemetrySnapshot."
    )]
    async fn dev_telemetry(&self) -> Result<CallToolResult, ErrorData> {
        match self.ipc.call(McpProfile::Dev, McpOp::DevTelemetry).await {
            Ok(McpResult::DevTelemetry(snapshot)) => json_ok(&snapshot),
            Ok(_) => tool_err("unexpected IPC response variant for dev_telemetry"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Tails filtered tracing logs from the target bridge ring buffer.
    #[tool(
        name = "dev_logs",
        description = "DEV ONLY: tails filtered tracing logs by level, target_prefix, and limit."
    )]
    async fn dev_logs(
        &self,
        Parameters(params): Parameters<DevLogsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let limit = Some(params.limit.unwrap_or(100).min(MAX_DEV_LOGS_LIMIT));
        match self
            .ipc
            .call(
                McpProfile::Dev,
                McpOp::DevLogs {
                    level: params.level,
                    target: params.target_prefix,
                    limit,
                },
            )
            .await
        {
            Ok(McpResult::DevLogs { entries }) => {
                json_ok(&serde_json::json!({ "entries": entries }))
            }
            Ok(_) => tool_err("unexpected IPC response variant for dev_logs"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Reads, diffs, patches, switches profile, or verifies config migration.
    #[tool(
        name = "dev_config",
        description = "DEV ONLY: get, diff, patch, switch_profile (gaming|workstation), or verify_migration on bridge configuration."
    )]
    async fn dev_config(
        &self,
        Parameters(params): Parameters<DevConfigParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if matches!(params.action, DevConfigActionParam::SwitchProfile)
            && !matches!(
                params.profile.as_deref(),
                Some("gaming") | Some("workstation")
            )
        {
            return Err(ErrorData::invalid_params(
                "switch_profile requires profile to be 'gaming' or 'workstation'",
                None,
            ));
        }

        match self
            .ipc
            .call(
                McpProfile::Dev,
                McpOp::DevConfig {
                    action: params.action.into(),
                    key: params.key,
                    value_json: params.value_json,
                    profile: params.profile,
                },
            )
            .await
        {
            Ok(McpResult::DevConfig {
                json,
                applied,
                detail,
            }) => json_ok(&serde_json::json!({
                "json": json,
                "applied": applied,
                "detail": detail,
            })),
            Ok(_) => tool_err("unexpected IPC response variant for dev_config"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Injects or clears diagnostic streaming faults for resilience testing.
    #[tool(
        name = "dev_fault_inject",
        description = "DEV ONLY: injects or clears host diagnostic faults (idr_request, bandwidth_cap_kbps with optional duration_ms auto-expiry, clear_all; unimplemented transport faults return Unsupported)."
    )]
    async fn dev_fault_inject(
        &self,
        Parameters(params): Parameters<DevFaultInjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(val) = params.value
            && !val.is_finite()
        {
            return Err(ErrorData::invalid_params("value must be finite", None));
        }
        match self
            .ipc
            .call(
                McpProfile::Dev,
                McpOp::DevFaultInject {
                    kind: params.kind.into(),
                    value: params.value,
                    duration_ms: params.duration_ms,
                },
            )
            .await
        {
            Ok(McpResult::DevFaultInject { applied, detail }) => json_ok(&serde_json::json!({
                "applied": applied,
                "detail": detail,
            })),
            Ok(_) => tool_err("unexpected IPC response variant for dev_fault_inject"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Reports virtual-display, audio-route, and stuck-key watchdog health.
    #[tool(
        name = "dev_watchdogs",
        description = "DEV ONLY: returns virtual-display, audio-route, and stuck-key watchdog health report."
    )]
    async fn dev_watchdogs(&self) -> Result<CallToolResult, ErrorData> {
        match self.ipc.call(McpProfile::Dev, McpOp::DevWatchdogs).await {
            Ok(McpResult::DevWatchdogs(report)) => json_ok(&report),
            Ok(_) => tool_err("unexpected IPC response variant for dev_watchdogs"),
            Err(err) => tool_err(err.to_string()),
        }
    }

    /// Polls `session_status` with clean rate-limit backoff until a requested
    /// field matches `equals` or `timeout_ms` expires.
    #[tool(
        name = "dev_wait_for_state",
        description = "DEV ONLY: polls session_status with rate-limit backoff until a dotted JSON field equals the expected value or times out."
    )]
    async fn dev_wait_for_state(
        &self,
        Parameters(params): Parameters<DevWaitForStateParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let field = params.field.trim();
        if field.is_empty() {
            return Err(ErrorData::invalid_params(
                "field must be a non-empty dotted JSON path",
                None,
            ));
        }

        let timeout_ms = params
            .timeout_ms
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .min(MAX_WAIT_TIMEOUT_MS);
        let rate_limit = *self.max_actions_per_sec.lock().await;
        let base_interval = poll_interval_for_rate_limit(rate_limit).max(Duration::from_millis(
            params.poll_interval_ms.unwrap_or(MIN_POLL_INTERVAL_MS),
        ));
        let mut backoff = base_interval;

        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);
        let mut attempts: u64 = 0;
        let mut last_actual = Value::Null;
        let mut last_status = Value::Null;

        loop {
            attempts += 1;
            match self
                .ipc
                .call_with_raw(McpProfile::ComputerUse, McpOp::SessionStatus)
                .await
            {
                Ok((McpResult::SessionStatus(_), raw)) => {
                    self.cache_bridge_metadata(&raw).await;
                    backoff = base_interval;
                    let actual = extract_dotted_value(&raw, field)
                        .cloned()
                        .unwrap_or(Value::Null);
                    if actual == params.equals {
                        return json_ok(&serde_json::json!({
                            "matched": true,
                            "elapsed_ms": start.elapsed().as_millis() as u64,
                            "attempts": attempts,
                            "field": field,
                            "expected": params.equals,
                            "actual": actual,
                            "status": raw,
                        }));
                    }
                    last_actual = actual;
                    last_status = raw;
                }
                Ok(_) => return tool_err("unexpected IPC response variant for session_status"),
                Err(err) if err.is_rate_limited() => {
                    let next_ms = (backoff.as_millis() as u64)
                        .saturating_mul(2)
                        .min(MAX_RATE_LIMIT_BACKOFF_MS);
                    backoff = Duration::from_millis(next_ms);
                }
                Err(err) => return tool_err(err.to_string()),
            }

            if Instant::now() >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(backoff.min(remaining)).await;
        }

        json_ok(&serde_json::json!({
            "matched": false,
            "elapsed_ms": start.elapsed().as_millis() as u64,
            "attempts": attempts,
            "field": field,
            "expected": params.equals,
            "actual": last_actual,
            "status": last_status,
        }))
    }

    /// Captures a frame and asserts non-blankness, dimensions, and/or hash.
    #[tool(
        name = "dev_assert_frame",
        description = "DEV ONLY: captures a frame and verifies non-blank, expected dimensions/crop, or hash equality/inequality; returns frame_seq, timestamp_ms, and sha256_hash."
    )]
    async fn dev_assert_frame(
        &self,
        Parameters(params): Parameters<DevAssertFrameParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let format: WireCaptureFormat = params.format.unwrap_or_default().into();
        let crop = params.crop.map(CaptureCrop::from);
        let (capture, decoded, frame_seq) = match self
            .capture_decoded_frame(crop, params.max_width, Some(format))
            .await
        {
            Ok(triple) => triple,
            Err(err) => return tool_err(err.to_string()),
        };

        let local_crop = effective_diff_region(decoded.image.width(), decoded.image.height(), crop);
        let processed = match crop_and_resize_cow(&decoded.image, local_crop, params.max_width) {
            Ok(img) => img,
            Err(msg) => return tool_err(msg),
        };
        let encoded = match encode_image(&processed, format) {
            Ok(enc) => enc,
            Err(msg) => return tool_err(msg),
        };
        let sha256_hash = encoded.sha256_hash;

        let blank = is_blank_frame(&processed);
        let expect_non_blank = params.expect_non_blank.unwrap_or(true);
        let mut failures = Vec::new();

        if expect_non_blank && blank {
            failures.push("frame is blank/uniform".to_owned());
        }
        if let Some(ew) = params.expect_width
            && processed.width() != ew
        {
            failures.push(format!(
                "width mismatch: expected {ew}, got {}",
                processed.width()
            ));
        }
        if let Some(eh) = params.expect_height
            && processed.height() != eh
        {
            failures.push(format!(
                "height mismatch: expected {eh}, got {}",
                processed.height()
            ));
        }
        if let Some(ref expected) = params.expect_hash_eq
            && !matches_expected_hash(expected, &sha256_hash, capture.frame_hash)
        {
            failures.push(format!(
                "hash equality failed: expected {expected}, got sha256={sha256_hash} frame_hash={}",
                capture.frame_hash
            ));
        }
        if let Some(ref unexpected) = params.expect_hash_ne
            && matches_expected_hash(unexpected, &sha256_hash, capture.frame_hash)
        {
            failures.push(format!(
                "hash inequality failed: frame matched excluded hash {unexpected}"
            ));
        }

        let passed = failures.is_empty();
        let report = serde_json::json!({
            "passed": passed,
            "failures": failures,
            "width": processed.width(),
            "height": processed.height(),
            "frame_seq": frame_seq,
            "timestamp_ms": decoded.timestamp_ms,
            "frame_hash": capture.frame_hash,
            "sha256_hash": sha256_hash,
            "blank": blank,
        });
        let text = serde_json::to_string(&report)
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
        if passed {
            Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
        } else {
            Ok(CallToolResult::error(vec![ContentBlock::text(text)]))
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RubylightMcpServer {
    fn get_info(&self) -> ServerConfig {
        let instructions = if self.dev_enabled {
            "Rubylight dual-mode MCP server (computer-use + dev diagnostics enabled). Call agent_control(action=\"request_control\") before screen_capture or input actions; control actions require explicit opt-in and human approval; human input always preempts."
        } else {
            "Rubylight computer-use MCP server. Call agent_control(action=\"request_control\") before screen_capture or input actions; control actions require explicit opt-in and human approval; human input always preempts."
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "rubylight-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(instructions)
    }
}

struct ChangeResponse<'a> {
    changed: bool,
    baseline_available: bool,
    diff_pct: Option<f64>,
    elapsed_ms: u64,
    frame_hash: u64,
    frame_seq: u64,
    timestamp_ms: u64,
    decoded: &'a DecodedFrame,
    region: Option<CaptureCrop>,
    max_width: Option<u32>,
    format: WireCaptureFormat,
    note: Option<&'static str>,
}

fn build_change_result(resp: ChangeResponse<'_>) -> Result<CallToolResult, ErrorData> {
    let local_crop = effective_diff_region(
        resp.decoded.image.width(),
        resp.decoded.image.height(),
        resp.region,
    );
    let processed = match crop_and_resize_cow(&resp.decoded.image, local_crop, resp.max_width) {
        Ok(img) => img,
        Err(msg) => return tool_err(msg),
    };
    let encoded = match encode_image(&processed, resp.format) {
        Ok(enc) => enc,
        Err(msg) => return tool_err(msg),
    };
    let mut summary = serde_json::json!({
        "changed": resp.changed,
        "baseline_available": resp.baseline_available,
        "diff_pct": resp.diff_pct,
        "elapsed_ms": resp.elapsed_ms,
        "frame_seq": resp.frame_seq,
        "timestamp_ms": resp.timestamp_ms,
        "frame_hash": resp.frame_hash,
        "sha256_hash": encoded.sha256_hash,
        "width": encoded.width,
        "height": encoded.height,
        "format": encoded.format,
    });
    if let Some(note) = resp.note {
        summary["note"] = Value::String(note.to_owned());
    }
    let text = serde_json::to_string(&summary)
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
    Ok(CallToolResult::success(vec![
        ContentBlock::image(encoded.base64_data, encoded.mime_type),
        ContentBlock::text(text),
    ]))
}

fn json_ok<T: Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string(value)
        .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn tool_err(message: impl Into<String>) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(
        message.into(),
    )]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_interval_leaves_headroom_below_rate_limit() {
        assert!(poll_interval_for_rate_limit(None) >= Duration::from_millis(150));
        assert!(poll_interval_for_rate_limit(Some(10)) >= Duration::from_millis(150));
        assert!(poll_interval_for_rate_limit(Some(5)) >= Duration::from_millis(300));
        assert!(poll_interval_for_rate_limit(Some(1)) >= Duration::from_millis(1_500));
        assert!(poll_interval_for_rate_limit(Some(60)) >= Duration::from_millis(150));
    }

    #[test]
    fn dotted_lookup_and_hash_matching() {
        let val = serde_json::json!({
            "mode": "work",
            "geometry": { "stream_width": 1920 }
        });
        assert_eq!(
            extract_dotted_value(&val, "mode"),
            Some(&serde_json::json!("work"))
        );
        assert_eq!(
            extract_dotted_value(&val, "geometry.stream_width"),
            Some(&serde_json::json!(1920))
        );
        assert_eq!(extract_dotted_value(&val, "geometry.missing"), None);

        assert!(matches_expected_hash("abcDEF", "abcdef", 42));
        assert!(matches_expected_hash("42", "abcdef", 42));
        assert!(matches_expected_hash("0x2a", "abcdef", 42));
        assert!(!matches_expected_hash("43", "abcdef", 42));
    }

    #[test]
    fn align_cached_baseline_crops_and_resizes_or_rejects_mismatched_dimensions() {
        let full = Arc::new(DecodedFrame {
            image: image::RgbaImage::from_pixel(64, 36, image::Rgba([10, 20, 30, 255])),
            frame_hash: 1,
            seq: 1,
            timestamp_ms: 100,
            crop: None,
            max_width: None,
        });
        let same = align_cached_baseline(&full, 64, 36, None, None).expect("exact match");
        assert_eq!(same.image.dimensions(), (64, 36));
        assert!(
            Arc::ptr_eq(&same, &full),
            "exact-size baseline alignment must share Arc without cloning RGBA pixels"
        );

        let crop = CaptureCrop {
            x: 0,
            y: 0,
            width: 32,
            height: 18,
        };
        let cropped_scaled =
            align_cached_baseline(&full, 16, 9, Some(crop), Some(16)).expect("cropped+scaled");
        assert_eq!(cropped_scaled.image.dimensions(), (16, 9));
        assert!(!Arc::ptr_eq(&cropped_scaled, &full));

        // Smaller cached crop cannot be stretched to a larger target frame.
        let small = Arc::new(DecodedFrame {
            image: image::RgbaImage::from_pixel(16, 9, image::Rgba([10, 20, 30, 255])),
            frame_hash: 2,
            seq: 2,
            timestamp_ms: 101,
            crop: None,
            max_width: None,
        });
        assert!(align_cached_baseline(&small, 64, 36, None, None).is_none());

        // A previously cropped/downscaled frame must not be re-cropped in the wrong coordinate space.
        let scaled = Arc::new(DecodedFrame {
            image: image::RgbaImage::from_pixel(32, 18, image::Rgba([10, 20, 30, 255])),
            frame_hash: 3,
            seq: 3,
            timestamp_ms: 102,
            crop: None,
            max_width: Some(32),
        });
        let sub = CaptureCrop {
            x: 0,
            y: 0,
            width: 16,
            height: 9,
        };
        assert!(align_cached_baseline(&scaled, 16, 9, Some(sub), None).is_none());
        assert!(align_cached_baseline(&scaled, 32, 18, None, Some(32)).is_some());
    }

    #[test]
    fn align_cached_baseline_has_zero_diff_against_bridge_on_static_checkerboard_and_text() {
        // Static high-frequency 1px checkerboard + crisp 1px monochrome text lines.
        let (w, h) = (160u32, 90u32);
        let mut full_img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 255, 255, 255]));
        for y in 0..h {
            for x in 0..80 {
                let c = if (x + y) % 2 == 0 { 0 } else { 255 };
                full_img.put_pixel(x, y, image::Rgba([c, c, c, 255]));
            }
        }
        // Crisp 1px glyphs in the right half.
        for y in 12..78 {
            for &x in &[92u32, 100, 108, 116, 124, 132, 140, 148] {
                full_img.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }
        for x in 92..150 {
            for &y in &[16u32, 44, 72] {
                full_img.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }

        let cached = Arc::new(DecodedFrame {
            image: full_img.clone(),
            frame_hash: 77,
            seq: 1,
            timestamp_ms: 1000,
            crop: None,
            max_width: None,
        });

        let region = Some(CaptureCrop {
            x: 8,
            y: 6,
            width: 144,
            height: 78,
        });
        let max_width = Some(72);

        // Simulate capture bridge scaling the exact same static frame with `crop_and_scale_rgba`.
        let (bridge_rgba, bw, bh) = rubylight_native_api::mcp_ipc::crop_and_scale_rgba(
            full_img.as_raw(),
            w,
            h,
            region,
            max_width,
            None,
        )
        .expect("bridge crop_and_scale_rgba");
        let bridge_frame = image::RgbaImage::from_raw(bw, bh, bridge_rgba).expect("RgbaImage");

        let aligned = align_cached_baseline(&cached, bw, bh, region, max_width)
            .expect("cached baseline must align to bridge output dimensions");
        let diff = pixel_diff_pct(&aligned.image, &bridge_frame, None).expect("diff");
        assert_eq!(
            diff, 0.0,
            "static checkerboard and crisp text must never false-trigger wait_for_visual_change"
        );
    }

    #[test]
    fn server_info_advertises_rubylight_mcp_and_mouse_action_accepts_action_alias() {
        let ipc = Arc::new(McpIpcClient::new(crate::ipc::IpcTargetMode::Auto, None));
        let server = RubylightMcpServer::new(ipc, false);
        let info = server.get_info();
        assert_eq!(info.server_info.name, "rubylight-mcp");
        assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"));

        let from_kind: MouseActionParams =
            serde_json::from_str(r#"{"kind":"move","x":10,"y":20}"#).expect("kind field");
        assert!(matches!(from_kind.kind, MouseActionKindParam::Move));

        let from_action: MouseActionParams =
            serde_json::from_str(r#"{"action":"click","x":10,"y":20}"#).expect("action alias");
        assert!(matches!(from_action.kind, MouseActionKindParam::Click));
    }
}
