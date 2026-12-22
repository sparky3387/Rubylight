//! Signed-in console setup and Work permissions. Discovery has no path to a
//! Windows settings write, a sign-in prompt, or a workstation attachment.
use super::{error, response};
use axum::{
    body::Bytes,
    http::{Method, StatusCode},
    response::Response,
};
use butterpollo_session::nucleus::mode::{self, Mode};
use butterpollo_session::workstation::access::{AccessChange, AccessError, Update};
use butterpollo_session::workstation::setup::{
    MAX_POLICY_BYTES, SetupRepairAction, SetupRepairKind, WorkstationProvisioning,
};
use butterpollo_stream::workstation::services::{self, StartupBlocker};
use butterpollo_stream::{state::Shared, workstation::runtime::Management};
use butterpollo_win_io::{
    audio_route::workstation::{PinRefusal, RouteChecks},
    workstation::{
        self, ConnectionStatus, SessionProtocol,
        controllers::{self, Exposure},
        supervisor::setup::ClipboardPreflight,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Pass,
    Blocked,
    Unknown,
    Pending,
}

#[derive(Serialize)]
struct Check {
    id: &'static str,
    state: State,
    title: &'static str,
    detail: String,
}

impl Check {
    fn new(id: &'static str, state: State, title: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            state,
            title,
            detail: detail.into(),
        }
    }
}

/// No WTS IDs, account names, COM error strings, GPU identifiers or endpoint
/// names cross the console boundary. Never infer isolation from discovery.
struct Discovery {
    build: Option<u32>,
    edition: Option<workstation::Edition>,
    console: Option<bool>,
    children: Option<bool>,
    child_busy: Option<bool>,
    listener: Option<bool>,
    routes: RouteChecks,
    controllers: Exposure,
    encoder: Option<&'static str>,
    clipboard: ClipboardPreflight,
}

impl Discovery {
    fn read(h: &Shared) -> Self {
        let session = workstation::inventory().ok();
        let console = session.as_ref().map(|snapshot| {
            snapshot.console_session_id == Some(snapshot.current_session_id)
                && snapshot.sessions.iter().any(|entry| {
                    entry.is_console_session
                        && entry.session_id == snapshot.current_session_id
                        && entry.connection_status == ConnectionStatus::Active
                        && entry.protocol == SessionProtocol::Console
                        && entry.belongs_to_console_account == Some(true)
                })
        });
        let children = session.as_ref().and_then(|s| s.child_sessions_enabled);
        let child_busy = session
            .as_ref()
            .filter(|s| s.child_session_id_known)
            .map(|s| s.child_session_id.is_some());
        // Avoid inspecting the listener at all when Windows cannot supply a child.
        let listener = (children == Some(true)).then(|| workstation::rdp::check().is_ok());
        let routes = RouteChecks::observe();
        // Take the last completed probe result. Opening the page must never
        // start an encoder, steal capacity from a game, or wait for a probe.
        let encoder = if h.probing_codecs.load(Ordering::Acquire) {
            None
        } else if h
            .encoder_probe_error
            .lock()
            .is_ok_and(|result| result.is_none())
        {
            h.probed_encoder.lock().ok().map(|encoder| *encoder)
        } else {
            Some("")
        };
        Self {
            build: workstation::windows_build(),
            edition: workstation::windows_edition(),
            console,
            children,
            child_busy,
            listener,
            routes,
            controllers: if console == Some(true) {
                controllers::observe()
            } else {
                Exposure::Unknown
            },
            encoder,
            clipboard: if console == Some(true) {
                workstation::supervisor::setup::clipboard_privacy_preflight()
            } else {
                ClipboardPreflight::Unknown
            },
        }
    }

    fn checks(&self) -> Vec<Check> {
        use State::*;
        let (os, build) = match self.build {
            Some(n) if n >= 10240 => match self.edition {
                Some(workstation::Edition::Home) => (
                    Blocked,
                    format!(
                        "Windows Home, build {n}. Workstation support on Home has not been verified. Keep using Games on this PC."
                    ),
                ),
                Some(edition) => {
                    let name = match edition {
                        workstation::Edition::Pro => "Pro",
                        workstation::Edition::Education => "Education",
                        workstation::Edition::Enterprise => "Enterprise",
                        workstation::Edition::Home => unreachable!(),
                    };
                    (
                        Pass,
                        format!(
                            "Windows {name}, build {n}. Sign-in and isolation are checked separately."
                        ),
                    )
                }
                None => (
                    Unknown,
                    format!("Windows build {n}. Compatibility with this edition is unconfirmed."),
                ),
            },
            Some(_) => (
                Blocked,
                "This feature targets Windows 10 and 11.".to_owned(),
            ),
            None => (Unknown, "The Windows build could not be read.".to_owned()),
        };
        let (console, sign_in) = match self.console {
            Some(true) => (Pass, "Rubylight is running in the active physical session."),
            Some(false) => (
                Blocked,
                "Sign in at the PC and open Rubylight in that session.",
            ),
            None => (
                Unknown,
                "Windows could not confirm the active sign-in. Check again at the PC.",
            ),
        };
        let (provider, reason) = match (self.children, self.child_busy, self.listener) {
            (Some(false), _, _) => (
                Blocked,
                "Windows child sessions are disabled. Automatic sign-in requires them to be enabled before you sign in at the PC. Keep your current Windows and firewall settings while support is being verified.",
            ),
            (Some(true), Some(true), _) => (
                Blocked,
                "A child session is already in use. Rubylight will leave it running.",
            ),
            (Some(true), Some(false), Some(true)) => (
                Pass,
                "The child session slot is free and the local Windows listener passed its checks. Windows may ask you to sign in at the PC if you used a smart card or signed in before child sessions were enabled.",
            ),
            (Some(true), Some(false), Some(false)) => (
                Blocked,
                "The local Windows listener could not be verified. Keep Network Level Authentication enabled.",
            ),
            _ => (
                Unknown,
                "Windows did not report whether an independent child session is available.",
            ),
        };
        let default_output = "Windows uses the virtual output as a default sound or communications device. Work needs a dedicated output. Check the Windows sound defaults after other sessions end, then refresh.";
        let (playback, output) = match self.routes.playback {
            Ok(()) => (
                Pending,
                "A separate virtual output is available. Playback and device removal still need testing. This check does not require a microphone.",
            ),
            Err(
                PinRefusal::SharedEndpoint
                | PinRefusal::SharedContainer
                | PinRefusal::DefaultContainer,
            ) => (
                Blocked,
                "The virtual output shares a device with another audio endpoint. Playback needs a dedicated output.",
            ),
            Err(PinRefusal::Notification | PinRefusal::UnstableInventory) => (
                Blocked,
                "Audio devices changed during the check. Refresh after Windows finishes switching devices.",
            ),
            Err(PinRefusal::DefaultOutput) => (Blocked, default_output),
            Err(PinRefusal::RenderCandidate) => (
                Blocked,
                "Work needs one identifiable virtual output separate from the PC’s default speakers.",
            ),
            Err(_) => (
                Unknown,
                "Windows could not confirm a separate virtual output. Playback stays off.",
            ),
        };
        let (audio, route) = match self.routes.duplex {
            Ok(()) => (
                Pending,
                "A separate virtual output and microphone are available. Routing and device removal still need verification.",
            ),
            Err(PinRefusal::SharedContainer | PinRefusal::SharedEndpoint) => (
                Blocked,
                "A virtual audio device shares hardware or an endpoint with another audio route. Work needs two independent devices.",
            ),
            Err(PinRefusal::DefaultContainer) => (
                Blocked,
                "A virtual audio device also serves the local desktop. Work needs devices separate from the PC’s defaults.",
            ),
            Err(PinRefusal::DefaultOutput) => (Blocked, default_output),
            Err(PinRefusal::DefaultMicrophone) => (
                Blocked,
                "Windows uses the virtual microphone as a default recording or communications device. Work needs a dedicated microphone. Check the Windows recording defaults after other sessions end, then refresh.",
            ),
            Err(PinRefusal::RenderCandidate) => (
                Blocked,
                "Work needs one identifiable virtual output separate from the PC’s default speakers.",
            ),
            Err(PinRefusal::CaptureCandidate) => (
                Blocked,
                "Work needs one identifiable virtual microphone separate from the PC’s default microphone.",
            ),
            Err(PinRefusal::Notification | PinRefusal::UnstableInventory) => (
                Blocked,
                "Audio devices changed during the check. Refresh after Windows finishes switching devices.",
            ),
            Err(
                PinRefusal::Com | PinRefusal::Watch | PinRefusal::Inventory | PinRefusal::Unknown,
            ) => (
                Blocked,
                "A dedicated pair of virtual audio devices could not be confirmed. Work will never switch to the PC’s speakers or microphone.",
            ),
        };
        let (controllers, guidance) = match self.controllers {
            Exposure::Unrestricted => (
                Blocked,
                "A game controller on this PC has no Windows session restriction. An isolated background game could respond to local input.",
            ),
            Exposure::OtherSession => (
                Blocked,
                "Windows lists a game controller assigned to a different session. Rubylight cannot confirm who receives its input.",
            ),
            Exposure::UnmappedXinput => (
                Blocked,
                "Windows reports an Xbox-compatible controller. Rubylight cannot verify which session receives its input.",
            ),
            Exposure::Changed => (
                Blocked,
                "The controller list changed during the check. Refresh once the devices have settled.",
            ),
            Exposure::SessionScoped => (
                Pending,
                "Windows restricts the detected controllers to this session. The game still needs a separate controller check in its own session.",
            ),
            Exposure::NoneVisible => (
                Pending,
                "No controller was detected locally. A background game still needs a verified input route in its own session.",
            ),
            Exposure::Unknown => (
                Unknown,
                "Rubylight could not check controller access on the local Windows desktop.",
            ),
        };
        let (gpu, codec) = match self.encoder {
            Some("qsv") => (Pass, "Intel Quick Sync passed the host’s codec probe."),
            Some("amf") => (Pass, "AMD AMF passed the host’s codec probe."),
            Some("nvenc") => (Pass, "NVIDIA NVENC passed the host’s codec probe."),
            Some(_) => (
                Blocked,
                "No supported hardware encoder passed the host probe. Check the GPU driver and encoder settings.",
            ),
            None => (
                Unknown,
                "A finished hardware encoder probe is unavailable. Check again after startup.",
            ),
        };
        let (clipboard_state, clipboard_detail) = match self.clipboard {
            ClipboardPreflight::HistoryEnabled => (
                Blocked,
                "Windows Clipboard history is turned on for this account. Turn off Clipboard history and sync across devices before starting Work.",
            ),
            ClipboardPreflight::RoamingEnabled => (
                Blocked,
                "Windows Clipboard sync across devices is turned on for this account. Turn off Clipboard history and sync before starting Work.",
            ),
            ClipboardPreflight::BothEnabled => (
                Blocked,
                "Windows Clipboard history and sync across devices are turned on for this account. Turn both off before starting Work.",
            ),
            ClipboardPreflight::Clear | ClipboardPreflight::Unknown => (
                Pending,
                "The worker checks that clipboard history and sync across devices are off in the remote session. The check reads settings only.",
            ),
        };
        vec![
            Check::new("windows", os, "Windows build", build),
            Check::new("console", console, "Local sign-in", sign_in),
            Check::new("provider", provider, "Independent desktop", reason),
            Check::new("encoder", gpu, "Hardware encoding", codec),
            Check::new("playback", playback, "Playback only", output),
            Check::new("audio", audio, "Isolated microphone", route),
            Check::new(
                "controllers",
                controllers,
                "Background game controllers",
                guidance,
            ),
            Check::new(
                "isolation",
                Pending,
                "Display and input isolation",
                "The worker must verify its desktop, keyboard focus, pointer target and devices before a stream can start.",
            ),
            Check::new(
                "clipboard",
                clipboard_state,
                "Clipboard privacy",
                clipboard_detail,
            ),
        ]
    }
}

fn refused(reason: AccessError) -> Response {
    match reason {
        AccessError::Conflict => error(
            StatusCode::CONFLICT,
            "Workstation access changed. Refresh before saving again.",
        ),
        AccessError::Invalid => error(
            StatusCode::BAD_REQUEST,
            "Check the device and its Work permissions.",
        ),
        AccessError::Unavailable => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Workstation permissions are unavailable. Check the host profile and try again.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum SetupCommand {
    SaveSetup {
        expected_revision: Option<u64>,
        provisioning: WorkstationProvisioning,
    },
    Repair {
        repair_id: SetupRepairKind,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum AgentCommandKind {
    Pause,
    Takeover,
    Approve { request_id: Option<String> },
    Deny,
    Reset,
}

fn parse_agent_command(body: &[u8]) -> Option<AgentCommandKind> {
    let val: Value = serde_json::from_slice(body).ok()?;
    let obj = val.as_object()?;
    let raw = match (obj.get("action"), obj.get("op")) {
        (Some(v), None) | (None, Some(v)) => v.as_str()?,
        _ => return None,
    };
    if raw == "approve_agent" {
        let request_id = match obj.len() {
            1 => None,
            2 => match obj.get("request_id")? {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                _ => return None,
            },
            _ => return None,
        };
        return Some(AgentCommandKind::Approve { request_id });
    }
    if obj.len() != 1 {
        return None;
    }
    match raw {
        "pause_agent" => Some(AgentCommandKind::Pause),
        "takeover_agent" => Some(AgentCommandKind::Takeover),
        "deny_agent" => Some(AgentCommandKind::Deny),
        "reset_agent" => Some(AgentCommandKind::Reset),
        _ => None,
    }
}

fn agent_hud_json(h: &Shared) -> Option<Value> {
    use butterpollo_session::mcp_bridge::unix_time_ms;
    use rubylight_native_api::mcp_ipc::AgentState;
    let bridge = butterpollo_stream::mcp_bridge::active_bridge(h)?;
    let snap = bridge.dispatcher().effective_session_status(unix_time_ms());
    let hud = snap.hud;
    let len = hud.recent_actions.len();
    let tail_start = len.saturating_sub(5);
    let recent: Vec<Value> = hud.recent_actions[tail_start..]
        .iter()
        .map(|entry| {
            json!({
                "timestamp_ms": entry.timestamp_ms,
                "tool": entry.tool,
                "summary": entry.summary,
                "outcome": entry.outcome,
            })
        })
        .collect();
    let mut payload = json!({
        "enabled": hud.enabled,
        "active": hud.active,
        "paused": hud.paused,
        "awaiting_approval": hud.state == AgentState::AwaitingApproval,
        "killed": hud.state == AgentState::Killed,
        "state": hud.state,
        "hotkey": hud.takeover_hotkey,
        "takeover_hotkey_registered": bridge.panic_hotkey_registered(),
        "cooldown_remaining_ms": hud.cooldown_remaining_ms,
        "recent_actions": recent,
    });
    if let Some(req_id) = snap.pending_request_id {
        payload["pending_request_id"] = json!(req_id);
    }
    Some(payload)
}

fn attach_agent_hud(h: &Shared, value: &mut Value) {
    let Some(agent) = agent_hud_json(h) else {
        return;
    };
    value["agent"] = agent.clone();
    if let Some(session_obj) = value.get_mut("session").and_then(|s| s.as_object_mut()) {
        session_obj.insert("agent".to_owned(), agent);
    }
}

fn repair(kind: SetupRepairKind) -> Value {
    use SetupRepairKind::*;
    let action = SetupRepairAction::for_kind(kind);
    let summary = match kind {
        EnableChildSessions => "Enable Windows child sessions. Save work and sign out and back in for automatic child sign-in.".to_owned(),
        DisableClipboardSync => "Turn off clipboard history and cloud sync for the signed-in Windows account. Confirm to change both settings.".to_owned(),
        VerifyRdpListener => "Ask the PC administrator to verify Remote Desktop Services, Network Level Authentication and the local RDP listener on port 3389. Keep firewall protections in place.".to_owned(),
        ConfigureVirtualAudio => "Select a dedicated non-default virtual playback device for Work or turn off playback. Isolated microphone forwarding needs no separate virtual device.".to_owned(),
        _ => action.detail,
    };
    json!({"id":kind,"label":action.title,"summary":summary,
        "requires_elevation":action.requires_elevation,"requires_restart":false,
        "requires_sign_out":kind==EnableChildSessions,
        "automated":matches!(kind, RetryCleanup | EnableChildSessions | DisableClipboardSync | RevalidatePolicy)})
}

fn enrich(
    h: &Shared,
    value: &mut Value,
    discovery: &Discovery,
    guidance: Option<SetupRepairKind>,
) -> Result<(), AccessError> {
    use SetupRepairKind::*;
    let (base, extra) = services::host_reserved_ports(h).map_err(|_| AccessError::Unavailable)?;
    value["host_base_port"] = json!(base);
    value["reserved_ports"] = json!(extra);
    // Sample before reading so a racing save can only make this view stale.
    value["provisioning_revision"] = json!(services::provisioning_revision(h));
    let configured = services::provisioning(h);
    let (mut state, mut message) = services::setup_state(h);
    if let Err(reason) = configured.as_ref() {
        state = "blocked";
        message = reason;
    }
    let recovery = services::cleanup_pending(h) || value["repair"]["id"] == "retry_cleanup";
    if recovery {
        state = "blocked";
        message = "Work cleanup is pending. Retry cleanup to verify the changes owned by this workstation.";
        value["repair"] = repair(RetryCleanup);
    } else if value["session"]["phase"] == "blocked" {
        state = "blocked";
        message = "Work stopped because a session isolation check failed. Verify the child session and its devices.";
    }
    let policy = configured.unwrap_or_default();
    let runtime = h.work_runtime.get();
    if runtime.is_some() && state == "unconfigured" {
        state = "ready";
        message = "Work is ready.";
    }
    let caps = runtime
        .as_ref()
        .map(|r| r.capabilities())
        .unwrap_or_default();
    value["capabilities"] = json!({
        "wheel_input":caps.wheel_input, "pen_input":caps.pen_input, "security_key":caps.security_key,
        "clipboard_image":caps.clipboard_image,"files_download":caps.files_download,
        "multi_app":caps.multi_app,"microphone":cfg!(windows) || caps.microphone,"desktop_presentation":caps.desktop_presentation
    });
    let mut setup = json!(policy);
    for (i, app) in policy.applications.iter().enumerate() {
        setup["applications"][i]["name"] = json!(app.name);
    }
    value["provisioning"] = setup;
    value["setup_state"] = json!(state);
    value["setup_message"] = json!(message);
    if let Some(kind) = guidance {
        let action = repair(kind);
        value["setup_message"] = action["summary"].clone();
        value["repair"] = action;
    }
    let value_has_session = matches!(
        value["session"]["phase"].as_str(),
        Some("active" | "detached")
    );
    let mut clipboard_blocked = false;
    if let Some(checks) = value["checks"].as_array_mut() {
        for row in checks.iter_mut() {
            let kind = match row["id"].as_str() {
                Some("provider") if recovery => {
                    row["state"] = json!("blocked");
                    row["detail"] = json!(message);
                    RetryCleanup
                }
                Some("provider") if discovery.children == Some(false) => EnableChildSessions,
                Some("provider") if discovery.listener == Some(false) => VerifyRdpListener,
                Some("provider")
                    if state == "ready"
                        && discovery.child_busy == Some(true)
                        && value_has_session =>
                {
                    row["state"] = json!("pass");
                    row["detail"] = json!("The supervised child session is running.");
                    continue;
                }
                Some("provider") if runtime.is_none() && row["state"] != json!("pass") => {
                    ConfigureApplications
                }
                Some("provider") => continue,
                Some("playback") if !policy.playback => {
                    row["state"] = json!("pass");
                    row["detail"] = json!("Playback is off.");
                    continue;
                }
                Some("playback") if state == "ready" => {
                    row["state"] = json!("pass");
                    row["detail"] = json!("Work verified its isolated playback route.");
                    continue;
                }
                Some("audio") => {
                    if !policy.microphone {
                        row["state"] = json!("pass");
                        row["detail"] = json!("Microphone forwarding is off.");
                    } else if state == "ready" {
                        row["state"] = json!("pass");
                        row["detail"] = json!("Work verified its isolated microphone route.");
                    } else if row["state"] != json!("blocked") {
                        row["state"] = json!("pending");
                        row["detail"] = json!(
                            "Microphone forwarding is enabled and will be verified when Work starts."
                        );
                    }
                    continue;
                }
                Some("playback") => ConfigureVirtualAudio,
                Some("clipboard" | "isolation") if state == "ready" => {
                    row["state"] = json!("pass");
                    row["detail"] = json!("Verified by the limited Windows child worker.");
                    continue;
                }
                Some("clipboard") => DisableClipboardSync,
                Some("isolation") if !policy.enabled => ConfigureApplications,
                Some("isolation" | "encoder") => RevalidatePolicy,
                _ => continue,
            };
            row["repair"] = repair(kind);
        }
        clipboard_blocked = checks
            .iter()
            .any(|row| row["id"] == json!("clipboard") && row["state"] == json!("blocked"));
    }
    if value.get("repair").is_none() && state != "ready" {
        if discovery.children == Some(false) {
            value["repair"] = repair(EnableChildSessions);
        } else if clipboard_blocked {
            value["repair"] = repair(DisableClipboardSync);
        }
    }
    Ok(())
}

pub(super) async fn handle(h: Shared, mut method: Method, mut body: Bytes) -> Response {
    let mut guidance = None;
    if method == Method::POST
        && body.len() <= 1024
        && let Some(cmd) = parse_agent_command(&body)
    {
        use butterpollo_session::mcp_bridge::unix_time_ms;
        let Some(bridge) = butterpollo_stream::mcp_bridge::active_bridge(&h) else {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "The host MCP bridge is not active.",
            );
        };
        let now_ms = unix_time_ms();
        match cmd {
            AgentCommandKind::Pause => {
                let _ = bridge.note_human_input(now_ms);
            }
            AgentCommandKind::Takeover => {
                let _ = bridge.human_takeover(now_ms);
            }
            AgentCommandKind::Approve { request_id } => {
                use butterpollo_session::mcp_bridge::AgentActionError;
                if let Err(err) = bridge
                    .dispatcher()
                    .approve_local_for_request(request_id.as_deref().unwrap_or(""), now_ms)
                {
                    return match err {
                        AgentActionError::Disabled => error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Host AI agent control is disabled.",
                        ),
                        AgentActionError::Conflict(msg) => error(StatusCode::CONFLICT, &msg),
                        AgentActionError::Internal(msg) => {
                            error(StatusCode::SERVICE_UNAVAILABLE, &msg)
                        }
                    };
                }
            }
            AgentCommandKind::Deny => {
                let _ = bridge.deny_local(now_ms);
            }
            AgentCommandKind::Reset => {
                bridge.reset_kill_local();
            }
        }
        method = Method::GET;
        body = Bytes::new();
    }
    if method == Method::POST
        && body.len() <= MAX_POLICY_BYTES + 1024
        && let Ok(command) = serde_json::from_slice::<SetupCommand>(&body)
    {
        use SetupRepairKind::*;
        if let SetupCommand::Repair {
            repair_id: kind @ (VerifyRdpListener | ConfigureVirtualAudio | ConfigureApplications),
        } = &command
        {
            guidance = Some(*kind);
        }
        let host = h.clone();
        let result = tokio::task::spawn_blocking(move || match command {
            SetupCommand::SaveSetup {
                provisioning,
                expected_revision,
            } => services::configure(&host, Some(provisioning), None, expected_revision),
            SetupCommand::Repair {
                repair_id: VerifyRdpListener | ConfigureVirtualAudio | ConfigureApplications,
            } => Ok(()),
            SetupCommand::Repair { repair_id } => {
                services::configure(&host, None, Some(repair_id), None)
            }
        })
        .await;
        match result {
            Ok(Ok(())) => {
                method = Method::GET;
                body = Bytes::new();
            }
            Ok(Err(services::STALE_SETUP)) => {
                return error(StatusCode::CONFLICT, services::STALE_SETUP);
            }
            Ok(Err(message)) => return error(StatusCode::BAD_REQUEST, message),
            Err(_) => return refused(AccessError::Unavailable),
        }
    }
    if let Some(runtime) = h.work_runtime.get() {
        let op = match method {
            Method::GET if body.is_empty() => Management::Status,
            Method::GET => return refused(AccessError::Invalid),
            Method::POST if body.len() > 16 * 1024 => {
                return error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "The Work request is too large.",
                );
            }
            Method::POST => match serde_json::from_slice(&body) {
                Ok(Management::Grant { grant, .. }) if grant.security_key && !grant.control => {
                    return refused(AccessError::Invalid);
                }
                Ok(op) => op,
                Err(_) => return refused(AccessError::Invalid),
            },
            _ => return error(StatusCode::METHOD_NOT_ALLOWED, "Use GET or POST."),
        };
        let status = matches!(op, Management::Status);
        let result = tokio::task::spawn_blocking(move || {
            let mut value = runtime.management(&h, op)?;
            if status {
                let discovery = Discovery::read(&h);
                value["checks"] = json!(discovery.checks());
                enrich(&h, &mut value, &discovery, guidance)
                    .map_err(|_| rubylight_native_api::error::ErrorCode::Internal)?;
                let config = h
                    .config
                    .read()
                    .map_err(|_| rubylight_native_api::error::ErrorCode::Internal)?;
                value["background_mode"] = json!(match mode::parse(config.get(mode::KEY, "")) {
                    Ok(Mode::Workstation) => "workstation",
                    Ok(Mode::Nucleus) => "coop_helper",
                    Err(_) => "invalid",
                });
                attach_agent_hud(&h, &mut value);
            }
            Ok::<_, rubylight_native_api::error::ErrorCode>(value)
        })
        .await;
        use rubylight_native_api::error::ErrorCode;
        return match result {
            Ok(Ok(value)) => response(StatusCode::OK, value),
            Ok(Err(ErrorCode::RevisionConflict | ErrorCode::NotSessionOwner)) => {
                refused(AccessError::Conflict)
            }
            Ok(Err(ErrorCode::InvalidRequest | ErrorCode::InvalidValue)) => {
                refused(AccessError::Invalid)
            }
            Ok(Err(ErrorCode::PermissionRequired)) => {
                error(StatusCode::FORBIDDEN, "Work access denied.")
            }
            _ => refused(AccessError::Unavailable),
        };
    }
    let update = match method {
        Method::GET if body.is_empty() => None,
        Method::GET => return error(StatusCode::BAD_REQUEST, "The setup check takes no body."),
        Method::POST if body.len() > 16 * 1024 => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "The Work permissions request is too large.",
            );
        }
        Method::POST => match serde_json::from_slice::<Update>(&body) {
            Ok(Update::Grant { grant, .. }) if grant.security_key && !grant.control => {
                return refused(AccessError::Invalid);
            }
            Ok(request) => Some(request),
            Err(_) => return error(StatusCode::BAD_REQUEST, "Invalid Work permissions request."),
        },
        _ => return error(StatusCode::METHOD_NOT_ALLOWED, "Use GET or POST."),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<Value, AccessError> {
        let Some(request) = update else {
            let discovery = Discovery::read(&h);
            let mut checks = discovery.checks();
            let readiness_msg = services::readiness(&h.directory);
            let clipboard_already_blocked = checks
                .iter()
                .any(|c| c.id == "clipboard" && c.state == State::Blocked);
            match services::blocker(&h.directory) {
                Some(StartupBlocker::Clipboard) => {
                    if let Some(row) = checks.iter_mut().find(|c| c.id == "clipboard") {
                        row.state = State::Blocked;
                        row.detail = readiness_msg.to_owned();
                    }
                }
                Some(blocker @ (StartupBlocker::Audio | StartupBlocker::Microphone)) => {
                    let target = if blocker == StartupBlocker::Audio
                        && services::provisioning(&h).unwrap_or_default().playback
                    {
                        "playback"
                    } else {
                        "audio"
                    };
                    if let Some(row) = checks.iter_mut().find(|c| c.id == target) {
                        row.state = State::Blocked;
                        row.detail = readiness_msg.to_owned();
                    }
                }
                Some(StartupBlocker::Isolation) if !clipboard_already_blocked => {
                    if let Some(row) = checks.iter_mut().find(|c| c.id == "isolation") {
                        row.state = State::Blocked;
                        row.detail = readiness_msg.to_owned();
                    }
                }
                Some(StartupBlocker::Provider) => {
                    if let Some(provider) = checks.iter_mut().find(|c| c.id == "provider") {
                        provider.state = State::Blocked;
                        provider.detail = format!("{} {}", readiness_msg, provider.detail);
                    }
                }
                _ => {}
            }
            let background_mode = {
                let config = h.config.read().map_err(|_| AccessError::Unavailable)?;
                match mode::parse(config.get(mode::KEY, "")) {
                    Ok(Mode::Workstation) => "workstation",
                    Ok(Mode::Nucleus) => "coop_helper",
                    Err(_) => "invalid",
                }
            };
            let paired = h.paired.read().map_err(|_| AccessError::Unavailable)?;
            let access = h.work_access.snapshot(&paired.clients)?;
            // The installed provider has not completed verification.
            drop(paired);
            let mut value = json!({
                "enabled": false, "checks": checks, "access": access,
                "background_mode": background_mode,
            });
            enrich(&h, &mut value, &discovery, guidance)?;
            attach_agent_hud(&h, &mut value);
            return Ok(value);
        };
        // Keep the pairing list stable through the compare-and-swap. Never
        // hold the pairing lock during provider teardown.
        let paired = h.paired.read().map_err(|_| AccessError::Unavailable)?;
        let (access, change) = h.work_access.update_with_target(&paired.clients, request)?;
        drop(paired);
        if let Some(live) = h.workspaces.get()
            && !match change {
                AccessChange::Device(device) => live.invalidate(Some(&device)),
                AccessChange::All => live.invalidate(None),
                AccessChange::Profile => true,
            }
        {
            // The grant is already saved. Never replay a mutation or claim
            // that an interrupted cleanup succeeded.
            return Err(AccessError::Unavailable);
        }
        Ok(json!(access))
    })
    .await;
    match result {
        Ok(Ok(value)) => response(StatusCode::OK, value),
        Ok(Err(reason)) => refused(reason),
        Err(_) => refused(AccessError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unavailable() -> Discovery {
        Discovery {
            build: None,
            edition: None,
            console: None,
            children: None,
            child_busy: None,
            listener: None,
            routes: RouteChecks {
                playback: Err(PinRefusal::Unknown),
                duplex: Err(PinRefusal::Unknown),
            },
            controllers: Exposure::Unknown,
            encoder: None,
            clipboard: ClipboardPreflight::Unknown,
        }
    }

    #[test]
    fn clipboard_preflight_blocks_when_history_or_roaming_is_enabled_and_stays_pending_when_clear()
    {
        for (preflight, expected_state, needle) in [
            (
                ClipboardPreflight::HistoryEnabled,
                State::Blocked,
                "Clipboard history is turned on",
            ),
            (
                ClipboardPreflight::RoamingEnabled,
                State::Blocked,
                "sync across devices is turned on",
            ),
            (
                ClipboardPreflight::BothEnabled,
                State::Blocked,
                "history and sync across devices are turned on",
            ),
            (ClipboardPreflight::Clear, State::Pending, "settings only"),
            (ClipboardPreflight::Unknown, State::Pending, "settings only"),
        ] {
            let mut d = unavailable();
            d.clipboard = preflight;
            let row = d
                .checks()
                .into_iter()
                .find(|c| c.id == "clipboard")
                .unwrap();
            assert_eq!(row.state, expected_state);
            assert!(row.detail.contains(needle));
        }
    }

    #[test]
    fn windows_build_alone_never_confirms_edition_compatibility() {
        let mut d = unavailable();
        d.build = Some(26100);
        assert_eq!(d.checks()[0].state, State::Unknown);
        d.edition = Some(workstation::Edition::Home);
        assert_eq!(d.checks()[0].state, State::Blocked);
        assert!(d.checks()[0].detail.contains("Windows Home"));
        d.edition = Some(workstation::Edition::Education);
        assert_eq!(d.checks()[0].state, State::Pass);
        assert!(d.checks()[0].detail.contains("Windows Education"));
        d.edition = Some(workstation::Edition::Enterprise);
        assert_eq!(d.checks()[0].state, State::Pass);
        d.build = Some(9600);
        assert_eq!(d.checks()[0].state, State::Blocked);
    }

    #[test]
    fn controller_discovery_explains_blockers_without_claiming_private_input() {
        for (exposure, state, detail) in [
            (Exposure::Unknown, State::Unknown, "could not check"),
            (Exposure::Changed, State::Blocked, "changed"),
            (Exposure::Unrestricted, State::Blocked, "local input"),
            (Exposure::OtherSession, State::Blocked, "different session"),
            (Exposure::UnmappedXinput, State::Blocked, "which session"),
            (Exposure::NoneVisible, State::Pending, "No controller"),
            (
                Exposure::SessionScoped,
                State::Pending,
                "separate controller check",
            ),
        ] {
            let mut d = unavailable();
            d.controllers = exposure;
            let row = d
                .checks()
                .into_iter()
                .find(|c| c.id == "controllers")
                .unwrap();
            assert_eq!(row.state, state);
            assert!(row.detail.contains(detail));
        }
    }

    #[test]
    fn shared_or_uncertain_audio_blocks_work_with_specific_guidance() {
        let mut d = unavailable();
        for (refusal, guidance) in [
            (PinRefusal::SharedContainer, "independent devices"),
            (PinRefusal::SharedEndpoint, "independent devices"),
            (PinRefusal::DefaultContainer, "local desktop"),
            (
                PinRefusal::DefaultOutput,
                "default sound or communications device",
            ),
            (
                PinRefusal::DefaultMicrophone,
                "default recording or communications device",
            ),
            (PinRefusal::RenderCandidate, "virtual output"),
            (PinRefusal::CaptureCandidate, "virtual microphone"),
            (PinRefusal::Notification, "Refresh"),
            (PinRefusal::UnstableInventory, "Refresh"),
            (PinRefusal::Unknown, "could not be confirmed"),
        ] {
            d.routes.duplex = Err(refusal);
            let checks = d.checks();
            let audio = checks.iter().find(|c| c.id == "audio").unwrap();
            assert_eq!(audio.state, State::Blocked);
            assert!(audio.detail.contains(guidance));
            assert!(!audio.detail.contains(&format!("{refusal:?}")));
        }
    }

    #[test]
    fn a_default_output_explains_both_blocked_routes_without_changing_the_device() {
        let mut d = unavailable();
        d.routes.playback = Err(PinRefusal::DefaultOutput);
        d.routes.duplex = Err(PinRefusal::DefaultOutput);
        let checks = d.checks();
        for id in ["playback", "audio"] {
            let row = checks.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.state, State::Blocked);
            assert!(row.detail.contains("Windows uses the virtual output"));
            assert!(row.detail.contains("refresh"));
        }
    }

    #[test]
    fn output_only_is_independent_of_microphone_and_never_approves_routing() {
        let mut d = unavailable();
        d.routes.duplex = Err(PinRefusal::CaptureCandidate);
        for (result, state) in [
            (Ok(()), State::Pending),
            (Err(PinRefusal::SharedContainer), State::Blocked),
            (Err(PinRefusal::Notification), State::Blocked),
            (Err(PinRefusal::Inventory), State::Unknown),
        ] {
            d.routes.playback = result;
            let checks = d.checks();
            let check = |id| checks.iter().find(|row| row.id == id).unwrap();
            assert_eq!(check("playback").state, state);
            assert_eq!(check("audio").state, State::Blocked);
            assert_eq!(check("clipboard").state, State::Pending);
            assert!(check("clipboard").detail.contains("settings only"));
        }
    }

    #[test]
    fn disabled_unknown_and_occupied_providers_are_distinct() {
        let mut d = unavailable();
        assert_eq!(d.checks()[2].state, State::Unknown);
        d.children = Some(false);
        assert_eq!(d.checks()[2].state, State::Blocked);
        assert!(d.checks()[2].detail.contains("before you sign in"));
        d.children = Some(true);
        d.child_busy = Some(true);
        d.listener = Some(true);
        assert!(d.checks()[2].detail.contains("already in use"));
        d.child_busy = Some(false);
        d.listener = Some(false);
        assert_eq!(d.checks()[2].state, State::Blocked);
    }

    #[test]
    fn successful_discovery_never_promotes_audio_or_input_to_verified() {
        for encoder in ["amf", "nvenc", "qsv"] {
            let d = Discovery {
                build: Some(26100),
                edition: Some(workstation::Edition::Pro),
                console: Some(true),
                children: Some(true),
                child_busy: Some(false),
                listener: Some(true),
                routes: RouteChecks {
                    playback: Ok(()),
                    duplex: Ok(()),
                },
                controllers: Exposure::NoneVisible,
                encoder: Some(encoder),
                clipboard: ClipboardPreflight::Clear,
            };
            let checks = d.checks();
            assert!(checks[..4].iter().all(|c| c.state == State::Pass));
            assert!(checks[2].detail.contains("smart card"));
            assert!(
                checks[2]
                    .detail
                    .contains("before child sessions were enabled")
            );
            assert!(checks[4..].iter().all(|c| c.state == State::Pending));
        }
        let d = Discovery {
            encoder: Some("unknown-secret-adapter"),
            ..unavailable()
        };
        assert!(
            !serde_json::to_string(&d.checks())
                .unwrap()
                .contains("secret-adapter")
        );
    }

    #[test]
    fn parse_agent_command_accepts_known_actions_and_rejects_extra_fields() {
        assert_eq!(
            parse_agent_command(br#"{"action":"pause_agent"}"#),
            Some(AgentCommandKind::Pause)
        );
        assert_eq!(
            parse_agent_command(br#"{"op":"takeover_agent"}"#),
            Some(AgentCommandKind::Takeover)
        );
        assert_eq!(
            parse_agent_command(br#"{"action":"approve_agent"}"#),
            Some(AgentCommandKind::Approve { request_id: None })
        );
        assert_eq!(
            parse_agent_command(br#"{"action":"approve_agent","request_id":"req-4"}"#),
            Some(AgentCommandKind::Approve {
                request_id: Some("req-4".to_owned())
            })
        );
        assert_eq!(
            parse_agent_command(br#"{"action":"approve_agent","extra":true}"#),
            None
        );
        assert_eq!(
            parse_agent_command(br#"{"action":"approve_agent","request_id":123}"#),
            None
        );
        assert_eq!(
            parse_agent_command(br#"{"action":"deny_agent"}"#),
            Some(AgentCommandKind::Deny)
        );
        assert_eq!(
            parse_agent_command(br#"{"action":"reset_agent"}"#),
            Some(AgentCommandKind::Reset)
        );
        assert_eq!(
            parse_agent_command(br#"{"op":"reset_agent"}"#),
            Some(AgentCommandKind::Reset)
        );
        assert_eq!(parse_agent_command(br#"{"action":"unknown"}"#), None);
        assert_eq!(
            parse_agent_command(br#"{"action":"pause_agent","extra":true}"#),
            None
        );
        assert_eq!(
            parse_agent_command(br#"{"op":"grant","expected_revision":1}"#),
            None
        );
    }

    #[test]
    fn agent_hud_json_reports_takeover_hotkey_registered_flag() {
        use butterpollo_stream::mcp_bridge::{StreamMcpBridge, install_bridge, remove_bridge};
        use rubylight_native_api::mcp_ipc::AgentGuardConfig;
        use std::sync::Arc;

        let f = butterpollo_stream::state::test_support::Fixture::new();
        assert!(agent_hud_json(&f.host).is_none());

        let cfg = AgentGuardConfig {
            enabled: true,
            panic_hotkey: "Ctrl+Alt+Esc".to_owned(),
            ..Default::default()
        };
        let bridge = Arc::new(StreamMcpBridge::new(Arc::clone(&f.host), cfg, false));
        install_bridge(&f.host, Arc::clone(&bridge));

        let unregistered = agent_hud_json(&f.host).expect("agent HUD present");
        assert_eq!(unregistered["hotkey"], json!("Ctrl+Alt+Esc"));
        assert_eq!(unregistered["takeover_hotkey_registered"], json!(false));

        bridge.set_panic_hotkey_registered_for_test(true);
        let registered = agent_hud_json(&f.host).expect("agent HUD present");
        assert_eq!(registered["takeover_hotkey_registered"], json!(true));

        let _ = remove_bridge(&f.host);
    }

    #[tokio::test]
    async fn workstations_endpoint_exposes_agent_controls_without_active_work_session() {
        use butterpollo_session::mcp_bridge::unix_time_ms;
        use butterpollo_stream::mcp_bridge::{StreamMcpBridge, install_bridge, remove_bridge};
        use rubylight_native_api::mcp_ipc::{
            AgentControlAction, AgentGuardConfig, IPC_PROTOCOL_VERSION, McpIpcRequest, McpOp,
            McpProfile,
        };
        use std::sync::Arc;

        let f = butterpollo_stream::state::test_support::Fixture::new();
        assert!(f.host.work_runtime.get().is_none());

        let cfg = AgentGuardConfig {
            enabled: true,
            require_session_approval: true,
            panic_hotkey: "Ctrl+Alt+Esc".to_owned(),
            prefer_spectator_virtual_display: false,
            ..Default::default()
        };
        let bridge = Arc::new(StreamMcpBridge::new(Arc::clone(&f.host), cfg, false));
        install_bridge(&f.host, Arc::clone(&bridge));

        let request_control = |id: u64| {
            let resp = bridge.dispatcher().handle_request(
                McpIpcRequest {
                    id,
                    version: IPC_PROTOCOL_VERSION,
                    profile: McpProfile::ComputerUse,
                    op: McpOp::AgentControl {
                        action: AgentControlAction::RequestControl,
                        reason: Some("console fallback test".to_owned()),
                        limit: None,
                    },
                },
                unix_time_ms(),
            );
            assert!(resp.ok);
        };

        // 1. Awaiting approval with Work unconfigured & no session -> GET returns top-level agent
        //    with a unique monotonic pending_request_id.
        request_control(1);
        let initial = crate::test_support::value(
            handle(Arc::clone(&f.host), Method::GET, Bytes::new()).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(initial["enabled"], json!(false));
        assert!(initial.get("session").is_none() || initial["session"].is_null());
        assert_eq!(initial["agent"]["awaiting_approval"], json!(true));
        assert_eq!(initial["agent"]["takeover_hotkey_registered"], json!(false));
        let req_id = initial["agent"]["pending_request_id"]
            .as_str()
            .expect("pending_request_id present while awaiting approval")
            .to_owned();
        assert!(req_id.starts_with("req-") && req_id.len() > 8);

        // Unbound or stale Approve returns 409 Conflict without approving.
        for bad_approve in [
            Bytes::from_static(br#"{"action":"approve_agent"}"#),
            Bytes::from_static(br#"{"action":"approve_agent","request_id":"req-999"}"#),
        ] {
            let resp = handle(Arc::clone(&f.host), Method::POST, bad_approve).await;
            assert_eq!(resp.status(), StatusCode::CONFLICT);
        }

        // 2. Approve (with matching request_id), Pause, and Take over all succeed via POST
        //    without an active Work session.
        let approved = crate::test_support::value(
            handle(
                Arc::clone(&f.host),
                Method::POST,
                Bytes::from(
                    serde_json::to_vec(&json!({
                        "action": "approve_agent",
                        "request_id": req_id,
                    }))
                    .unwrap(),
                ),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(approved["agent"]["active"], json!(true));
        assert_eq!(approved["agent"]["awaiting_approval"], json!(false));
        assert!(approved["agent"].get("pending_request_id").is_none());

        let paused = crate::test_support::value(
            handle(
                Arc::clone(&f.host),
                Method::POST,
                Bytes::from_static(br#"{"action":"pause_agent"}"#),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(paused["agent"]["paused"], json!(true));

        let killed = crate::test_support::value(
            handle(
                Arc::clone(&f.host),
                Method::POST,
                Bytes::from_static(br#"{"action":"takeover_agent"}"#),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(killed["agent"]["killed"], json!(true));

        // 3. Reset kill switch via POST {"action":"reset_agent"} and verify Deny works without a Work session.
        let reset = crate::test_support::value(
            handle(
                Arc::clone(&f.host),
                Method::POST,
                Bytes::from_static(br#"{"action":"reset_agent"}"#),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(reset["agent"]["killed"], json!(false));
        assert_eq!(reset["agent"]["state"], json!("idle"));

        request_control(2);
        let denied = crate::test_support::value(
            handle(
                Arc::clone(&f.host),
                Method::POST,
                Bytes::from_static(br#"{"action":"deny_agent"}"#),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(denied["agent"]["awaiting_approval"], json!(false));
        assert_eq!(denied["agent"]["active"], json!(false));

        let _ = remove_bridge(&f.host);
    }
}
