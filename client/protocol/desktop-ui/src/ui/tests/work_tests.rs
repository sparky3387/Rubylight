//! Comprehensive unit tests for the Nightjar 8.0 Work destination, sub-views, grant gating,
//! compact auto-hiding toolbar, and confirmed lifecycle dialogs.

#![deny(clippy::undocumented_unsafe_blocks)]

use std::collections::BTreeSet;

use super::*;
use crate::ui::work::{
    apps::{APP_SEARCH_ID, APPS_MODE_DESKTOP_ID, OPEN_TERMINAL_ID},
    devices::{
        CLIPBOARD_READ_ID, CLIPBOARD_WRITE_ID, MIC_MUTE_ID, NOTIFICATIONS_ID,
        REMEMBER_IDENTITIES_ID,
    },
    dialogs::{
        WORK_DIALOG_CANCEL_ID, WORK_DIALOG_CONFIRM_DESKTOP_SHARING_ID, WORK_DIALOG_CONFIRM_END_ID,
        WORK_DIALOG_CONFIRM_RESTART_ID, WORK_DIALOG_CONFIRM_TRANSFER_ID,
        WORK_DIALOG_REAUTHORIZE_DESKTOP_SHARING_ID, WORK_DIALOG_SEPARATE_INSTANCE_ID, WorkDialog,
    },
    displays::{APPLY_DISPLAYS_ID, MATCH_CLIENT_ID},
    files::{
        FILES_CLIPBOARD_UPLOAD_ID, FILES_LOAD_MORE_ID, FILES_REFRESH_SHARES_ID, FILES_UPLOAD_ID,
        transfer_progress_bar_colors,
    },
    model::*,
    overview::{
        ACTION_DISCONNECT_ID, ACTION_END_ID, ACTION_HANDOFF_ID, ACTION_REFRESH_ID,
        ACTION_RESTART_ID, ACTION_RESUME_ID, ACTION_START_ID, ACTION_WATCH_ID,
        OVERVIEW_MODE_APPS_ID, OVERVIEW_MODE_DESKTOP_ID,
    },
    performance::{APPLY_CAPS_ID, BATTERY_SAVER_ID, RUN_DIAGNOSTICS_ID},
    toolbar::{
        TOOLBAR_CLIPBOARD_ID, TOOLBAR_DISCONNECT_ID, TOOLBAR_END_ID, TOOLBAR_FILES_ID,
        TOOLBAR_HANDOFF_CANCEL_ID, TOOLBAR_HANDOFF_CONFIRM_ID, TOOLBAR_HANDOFF_ID,
        TOOLBAR_MIC_MUTE_ID, TOOLBAR_MODE_APPS_ID, TOOLBAR_MODE_DESKTOP_ID, TOOLBAR_PIN_ID,
        TOOLBAR_RELEASE_INPUT_ID, TOOLBAR_RESTART_ID, TOOLBAR_REVEAL_ID, TOOLBAR_VIEWERS_ID,
        WorkToolbar, WorkToolbarState,
    },
};
use rubylight_native_api::workspace::Template;

fn offer_work(pc: &mut Host, view: bool) {
    let native: nightjar_policy::http::NativeCapabilities = serde_json::from_str(&format!(
        r#"{{"api_version":1,"host":{{"name":"PC","version":"8","unique_id":"pc"}},"features":["workstation.workspaces.v1"],"permissions":{{"list":true,"view":{view},"launch":true,"host_control":true}}}}"#
    ))
    .unwrap();
    let mut info = pc.info.take().unwrap_or_else(|| answer(true, 0));
    info.capabilities = nightjar_policy::http::HostCapabilities::from_server_info_xml(
        include_str!("../../../../../app/src/test/resources/protocol/rubylight-30-serverinfo.xml"),
    )
    .unwrap()
    .with_native(&native);
    pc.reach = Reach::Online;
    pc.info = Some(info);
    pc.native.work_offered = native.offers_workstation_workspaces();
    pc.native.capabilities = Some(native);
}

fn sample_work_state() -> WorkHostState {
    let mut peripherals_granted = BTreeSet::new();
    peripherals_granted.insert(PeripheralClass::Playback);
    peripherals_granted.insert(PeripheralClass::Microphone);

    WorkHostState {
        generation: 42,
        revision: 7,
        phase: WorkSessionPhase::Active,
        readiness: WorkReadiness {
            ready: true,
            summary: String::new(),
            windows_edition: "Windows 11 Pro".into(),
            session_provider: "Native child session".into(),
            encoder: "AMD AMF".into(),
            isolation_verified: true,
            webauthn_channel_bound: true,
            display_count: 1,
            checks: vec![
                ReadinessItem {
                    label: "Session boundary".into(),
                    ready: true,
                    detail: Some("Verified".into()),
                },
                ReadinessItem {
                    label: "Audio isolation".into(),
                    ready: true,
                    detail: None,
                },
            ],
            next_step: None,
        },
        grants: WorkGrants {
            view: true,
            control: true,
            wan: false,
            terminal: false,
            clipboard_read: true,
            clipboard_write: false,
            files_read: true,
            files_write: false,
            mounts: false,
            notifications: true,
            approval_required: true,
            local_auth_required: true,
            peripherals: peripherals_granted,
        },
        controller: Some(WorkMember {
            visit_id: 1,
            device: "ThinkPad".into(),
            role: WorkRole::Control,
            is_self: true,
            since_label: "4m ago".into(),
        }),
        viewer_choices: Default::default(),
        viewers: vec![WorkMember {
            visit_id: 9,
            device: "Galaxy Tab".into(),
            role: WorkRole::Viewer,
            is_self: false,
            since_label: "1m ago".into(),
        }],
        local_role: WorkRole::Control,
        presentation: PresentationMode::Desktop,
        active_display_id: Some(1),
        recent_workspaces: vec![RecentWorkspaceSummary {
            key: "ws-dev".into(),
            name: "Rust Backend".into(),
            template: Template::Development,
            apps: 3,
            displays: 2,
        }],
        apps: vec![
            WorkAppEntry {
                app_id: 101,
                name: "Code Studio".into(),
                category: "Development".into(),
                pinned: true,
                state: AppLaunchState::Running,
                presentation: Some(1),
                handoff: AppHandoffPolicy::DocumentHandoff {
                    open_on_pc: true,
                    document_hint: Some("workspace.sln".into()),
                    affects_original: "Original window on PC stays open until verified.".into(),
                },
                can_create_shortcut: true,
            },
            WorkAppEntry {
                app_id: 102,
                name: "Notes".into(),
                category: "Office".into(),
                pinned: false,
                state: AppLaunchState::Closed,
                presentation: None,
                handoff: AppHandoffPolicy::SeparateInstanceOnly,
                can_create_shortcut: true,
            },
            WorkAppEntry {
                app_id: 103,
                name: "SingleLock App".into(),
                category: "Utilities".into(),
                pinned: false,
                state: AppLaunchState::Closed,
                presentation: None,
                handoff: AppHandoffPolicy::RefusedSingleInstance {
                    reason: "Activating this single-instance app would focus the physical PC."
                        .into(),
                },
                can_create_shortcut: true,
            },
        ],
        processes: vec![
            WorkProcessEntry {
                pid: 4120,
                created_unix_ms: 1_700_000_001_000,
                label: "Code Studio".into(),
                kind: WorkProcessKind::App,
                cpu_pct: Some(12.5),
                memory_mib: Some(640),
                can_terminate: true,
            },
            WorkProcessEntry {
                pid: 4100,
                created_unix_ms: 1_700_000_000_500,
                label: "Workstation worker".into(),
                kind: WorkProcessKind::Worker,
                cpu_pct: Some(1.2),
                memory_mib: Some(48),
                can_terminate: false,
            },
        ],
        terminal: WorkTerminalState {
            running: false,
            app_id: None,
            note: Some("Runs under your standard user token.".into()),
        },
        displays: vec![WorkDisplayEntry {
            id: 1,
            label: "Work 1".into(),
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            scale_pct: 100,
            orientation: DisplayOrientation::Landscape,
            primary: true,
            refresh_hz: 60,
        }],
        saved_layouts: vec![SavedDisplayLayout {
            id: "single-desk".into(),
            name: "Primary desk".into(),
            display_count: 1,
            active: true,
        }],
        peripherals: vec![
            WorkPeripheralDevice {
                id: 11,
                class: PeripheralClass::Playback,
                name: "Virtual Work Speakers".into(),
                attached: true,
                active_recording: false,
                remembered: false,
            },
            WorkPeripheralDevice {
                id: 12,
                class: PeripheralClass::Microphone,
                name: "USB Desk Mic".into(),
                attached: true,
                active_recording: true,
                remembered: false,
            },
            WorkPeripheralDevice {
                id: 13,
                class: PeripheralClass::Usb,
                name: "3D SpaceMouse".into(),
                attached: false,
                active_recording: false,
                remembered: false,
            },
        ],
        device_settings: WorkDeviceSettings {
            clipboard_read_enabled: true,
            clipboard_write_enabled: false,
            notifications_enabled: false,
            remember_identities_opt_in: true,
            privacy_verified: true,
            mic_muted: false,
        },
        capabilities: WorkUiCapabilities {
            security_key: true,
            wheel_input: true,
            pen_input: true,
            clipboard_image: true,
            files_download: true,
            multi_app: true,
            microphone: true,
            desktop_presentation: true,
            multi_display: false,
            host_quality_controls: false,
            host_resource_controls: false,
            saved_layouts: false,
            drive_mounts: false,
            app_shortcuts: false,
        },
        shared_folders: vec![WorkSharedFolder {
            id: "proj".into(),
            share_id: 1,
            name: "Projects".into(),
            read_only: false,
            mounted: false,
        }],
        file_browser: WorkFileBrowserState::default(),
        drive_mounts: vec![WorkDriveMount {
            id: "drive-d".into(),
            label: "Local Work Drive".into(),
            mounted: false,
            read_only: false,
        }],
        file_offers: vec![WorkFileOffer {
            offer_id: 55,
            name: "report.pdf".into(),
            size_bytes: 2 * 1024 * 1024,
            source_label: String::new(),
            accepted: false,
            state: WorkFileOfferState::Pending,
        }],
        transfers: vec![
            WorkFileTransfer {
                transfer_id: 77,
                name: "archive.tar.zst".into(),
                direction: TransferDirection::Download,
                origin: TransferOrigin::Direct,
                bytes_done: 512 * 1024,
                bytes_total: 2 * 1024 * 1024,
                status: TransferStatus::PausedResumable,
                integrity_verified: false,
                requires_fresh_consent: true,
                detail: Some("Reattach detected; confirm resume to verify offset.".into()),
            },
            WorkFileTransfer {
                transfer_id: 78,
                name: "upload.bin".into(),
                direction: TransferDirection::Upload,
                origin: TransferOrigin::Direct,
                bytes_done: 0,
                bytes_total: 1024 * 1024,
                status: TransferStatus::AwaitingConsent,
                integrity_verified: false,
                requires_fresh_consent: true,
                detail: None,
            },
        ],
        quality_mode: WorkQualityMode::TextFullChroma,
        lossless_compat: LosslessCompatibility::Incompatible {
            reason: "Current decoder does not support exact 4:4:4 lossless output.".into(),
        },
        battery_saver: false,
        resource_profile: WorkResourceProfile::Balanced,
        custom_caps: CustomResourceCaps {
            cpu_cap_pct: 60,
            bandwidth_mbps: 45,
            max_fps: 60,
            gpu_cap_pct: Some(50),
            can_enforce_gpu_cap: false,
        },
        telemetry: Some(WorkTelemetry {
            scope_label: String::new(),
            cpu_pct: None,
            gpu_pct: None,
            vram_used_mib: None,
            vram_total_mib: None,
            ram_used_mib: None,
            ram_total_mib: None,
            bandwidth_kbps: 24_500,
            video_fps: 60.0,
            encode_ms: None,
            sample_age_ms: 40,
            contention_throttled: false,
        }),
        diagnostics: ConnectionDiagnostic {
            path_label: "Paired TLS 1.3 (rubylight-work/1)".into(),
            healthy: true,
            summary: String::new(),
            recovery_steps: Vec::new(),
        },
        status_notice: None,
        input_release_shortcut: "Ctrl+Alt+Shift+R".into(),
        recording_active: true,
        sharing_active: true,
    }
}

fn work_frames(work: Option<WorkHostState>) -> Frames {
    let mut f = home_with_games(1);
    f.size = vec2(1280.0, 2200.0);
    let pc = &mut f.hosts.list[0];
    offer_work(pc, true);
    pc.record.last_home_work = true;
    pc.native.work = work;
    f.settle();
    f
}

fn click_id(f: &mut Frames, id: Id) -> Vec<HostWorkIntent> {
    let _ = f.l.take_work_intents();
    let rect = f
        .ctx
        .read_response(id)
        .unwrap_or_else(|| panic!("widget {id:?} not laid out; drawn: {:?}", f.drawn))
        .rect;
    f.click_at(rect.center(), egui::PointerButton::Primary);
    f.l.take_work_intents()
}

fn focused_id(f: &Frames) -> Option<Id> {
    f.ctx.memory(|m| m.focused())
}

#[test]
fn work_destination_preserves_truthful_placeholder_when_host_work_control_is_none() {
    let mut f = work_frames(None);
    assert!(shows(&f, "No active Work session"));
    assert!(shows(&f, "Check again"));
    assert!(shows(&f, "Games"));
    assert!(shows(&f, "Go to PCs"));
    assert!(!shows(&f, "Applications"));
    assert!(!shows(&f, "Performance"));
    assert!(f.l.take_work_intents().is_empty());
}

#[test]
fn viewer_picker_requires_a_live_controller_and_uses_handles_instead_of_names() {
    use crate::ui::work::ViewerChoices;
    use rubylight_native_api::workstation::ViewerInvitee;

    let mut work = sample_work_state();
    let device = |id: &str, invited| ViewerInvitee {
        device: id.into(),
        name: "Study tablet".into(),
        invited,
    };
    work.viewer_choices =
        ViewerChoices::Devices(vec![device("hidden-a", true), device("hidden-b", false)]);
    let mut f = work_frames(Some(work));
    assert!(!shows(&f, "Invite viewer"));
    let host = f.hosts.list[0].id;
    let tag = WorkAttachmentTag {
        host_id: host,
        attachment_epoch: 6,
        generation: 42,
    };
    f.l.work_ui.set_active_attachment(Some(tag));
    f.settle();
    assert!(shows(&f, "Invite viewer"));
    assert!(!shows(&f, "Study tablet"));
    let intent = |intent| HostWorkIntent {
        host,
        attachment: Some(tag),
        intent,
    };
    assert_eq!(
        click_id(&mut f, Id::unique("work-viewer-picker")),
        vec![intent(WorkIntent::RefreshViewers)]
    );
    f.settle();
    assert!(shows(&f, "Study tablet"));
    assert!(shows(&f, "Invite again"));
    assert!(!shows(&f, "hidden-a") && !shows(&f, "hidden-b"));
    assert_eq!(
        click_id(&mut f, Id::unique(("work-viewer-invite", "hidden-b"))),
        vec![intent(WorkIntent::InviteViewer {
            device: "hidden-b".into()
        })]
    );
    f.hosts.list[0].native.work.as_mut().unwrap().viewer_choices = ViewerChoices::Devices(vec![]);
    f.settle();
    assert!(shows(&f, "No paired devices are available to invite."));
    assert!(!shows(&f, "Paired device key to invite as viewer"));
    f.hosts.list[0].native.work.as_mut().unwrap().viewer_choices = ViewerChoices::Manual;
    f.settle();
    assert!(shows(&f, "Paired device key to invite as viewer"));
    f.l.work_ui.set_active_attachment(Some(WorkAttachmentTag {
        attachment_epoch: 7,
        ..tag
    }));
    f.settle();
    assert!(!shows(&f, "Paired device key to invite as viewer"));
    f.hosts.list[0]
        .native
        .work
        .as_mut()
        .unwrap()
        .controller
        .as_mut()
        .unwrap()
        .is_self = false;
    f.settle();
    assert!(!shows(&f, "Invite viewer"));
}

#[test]
fn browser_invite_is_explicit_masked_and_bound_to_one_controller_visit() {
    use crate::ui::work::browser::Invite;
    use rubylight_native_api::workstation::BrowserGrant;
    use std::time::{Duration, Instant};
    let mut f = work_frames(Some(sample_work_state()));
    assert!(!shows(&f, "Invite browser"));
    let pc = &mut f.hosts.list[0];
    pc.record.address = "pc.example".to_owned();
    pc.record.http_port = 48523;
    let host = pc.id;
    let tag = WorkAttachmentTag {
        host_id: host,
        attachment_epoch: 6,
        generation: 42,
    };
    f.l.work_ui.set_active_attachment(Some(tag));
    let mut invite = Invite {
        attachment: tag,
        issued: None,
        pending: false,
        notice: None,
    };
    f.l.work_ui.set_browser_invite(Some(invite.clone()));
    f.settle();
    assert!(shows(&f, "Invite browser"));
    assert!(click_id(&mut f, Id::unique("work-browser-panel")).is_empty());
    f.settle();
    assert!(shows(&f, "https://pc.example:48525/work/"));
    assert!(click_id(&mut f, Id::unique("work-browser-copy-address")).is_empty());
    f.settle();
    assert!(shows(&f, "Address copied."));
    let intent = |action| HostWorkIntent {
        host,
        attachment: Some(tag),
        intent: WorkIntent::Browser(action),
    };
    assert_eq!(
        click_id(&mut f, Id::unique("work-browser-issue")),
        vec![intent(BrowserAction::Issue)]
    );
    invite.pending = true;
    f.l.work_ui.set_browser_invite(Some(invite.clone()));
    f.settle();
    assert!(click_id(&mut f, Id::unique("work-browser-issue")).is_empty());
    invite.pending = false;
    invite.issued = Some((
        std::sync::Arc::new(BrowserGrant {
            token: "private-token".to_owned(),
            expires_unix_ms: u64::MAX,
        }),
        Instant::now() + Duration::from_secs(60),
    ));
    f.l.work_ui.set_browser_invite(Some(invite.clone()));
    f.settle();
    assert!(!shows(&f, "private-token"));
    assert!(!format!("{:?}", f.l.work_ui).contains("private-token"));
    assert!(click_id(&mut f, Id::unique("work-browser-reveal")).is_empty());
    f.settle();
    assert!(shows(&f, "private-token"));
    assert_eq!(
        click_id(&mut f, Id::unique("work-browser-copy")),
        vec![intent(BrowserAction::Copy)]
    );
    assert_eq!(
        click_id(&mut f, Id::unique("work-browser-revoke")),
        vec![intent(BrowserAction::Revoke)]
    );
    f.l.work_ui.set_active_attachment(Some(WorkAttachmentTag {
        attachment_epoch: 7,
        ..tag
    }));
    f.l.work_ui.set_browser_invite(Some(invite));
    f.settle();
    assert!(!shows(&f, "private-token"));
    assert!(!shows(&f, "Copy code"));
    assert!(!shows(&f, "Invite browser"));
}

#[test]
fn work_overview_renders_readiness_never_autostarts_and_emits_lifecycle_intents() {
    let mut work = sample_work_state();
    work.phase = WorkSessionPhase::Idle;
    work.controller = None;
    let mut f = work_frames(Some(work));
    let host = f.hosts.list[0].id;

    // Restoring the Work tab must NEVER auto-start a stream.
    assert!(f.l.take_work_intents().is_empty());
    assert!(shows(&f, "Workstation ready to start"));
    assert!(shows(&f, "Windows 11 Pro · Native child session · AMD AMF"));
    assert!(shows(
        &f,
        "Local biometric or PIN verification on this device is required before attaching."
    ));
    assert!(shows(
        &f,
        "Local approval on the PC is required before starting, resuming, or taking control."
    ));

    // Start emits WorkIntent::Start only on explicit click.
    let intents = click_id(&mut f, Id::unique(ACTION_START_ID));
    assert_eq!(
        intents,
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Start
        }]
    );

    // Idle verified host hides the "Workstation displays" check row even if a stale
    // display entry was present, while keeping Start enabled.
    let w = f.hosts.list[0].native.work.as_mut().unwrap();
    w.readiness.checks.clear();
    w.readiness.display_count = 0;
    f.settle();
    assert!(shows(&f, "Isolation verified"));
    assert!(shows(&f, "Session isolation"));
    assert!(!shows(&f, "0 virtual displays"));
    assert!(!shows(&f, "Workstation displays"));

    // Legacy 8.0.0 idle/ended/detached hosts that report ready=false must still keep Start
    // and Resume enabled (matching Android parity) without showing a contradictory Console
    // remediation hint, while Blocked withholds them and shows remediation guidance.
    let w = f.hosts.list[0].native.work.as_mut().unwrap();
    w.readiness.ready = false;
    w.readiness.isolation_verified = false;
    w.phase = WorkSessionPhase::Idle;
    f.settle();
    assert!(shows(&f, "Workstation ready to start"));
    assert!(shows(&f, "Isolation unverified"));
    assert!(!shows(
        &f,
        "Next step: Check Rubylight Console -> Workstations on the PC to verify isolation and grants."
    ));
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_START_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Start
        }]
    );
    f.hosts.list[0].native.work.as_mut().unwrap().phase = WorkSessionPhase::Ended;
    f.settle();
    assert!(shows(&f, "Workstation ended · ready to start"));
    assert!(!shows(&f, "Workstation displays"));
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_START_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Start
        }]
    );
    f.hosts.list[0].native.work.as_mut().unwrap().phase = WorkSessionPhase::Detached;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_RESUME_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Resume
        }]
    );
    assert!(
        f.ctx.read_response(Id::unique(ACTION_WATCH_ID)).is_none(),
        "Detached workstation has no live controller/invitation so Watch must be hidden"
    );
    f.hosts.list[0].native.work.as_mut().unwrap().phase = WorkSessionPhase::Blocked;
    f.settle();
    assert!(shows(
        &f,
        "Next step: Check Rubylight Console -> Workstations on the PC to verify isolation and grants."
    ));
    assert!(f.ctx.read_response(Id::unique(ACTION_START_ID)).is_none());
    assert!(f.ctx.read_response(Id::unique(ACTION_RESUME_ID)).is_none());

    // Restore ready=true for the remaining Active/Detached lifecycle checks.
    let w = f.hosts.list[0].native.work.as_mut().unwrap();
    w.readiness.ready = true;
    w.readiness.isolation_verified = true;
    w.readiness.display_count = 1;

    // Detached phase offers Resume for controllers, never impossible Watch.
    f.hosts.list[0].native.work.as_mut().unwrap().phase = WorkSessionPhase::Detached;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_RESUME_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Resume
        }]
    );
    assert!(f.ctx.read_response(Id::unique(ACTION_WATCH_ID)).is_none());

    // View-only device in Detached phase sees waiting notice and neither Resume nor Watch.
    f.hosts.list[0].native.work.as_mut().unwrap().grants.control = false;
    f.settle();
    assert!(shows(
        &f,
        "Waiting for a controller to resume the workstation session."
    ));
    assert!(f.ctx.read_response(Id::unique(ACTION_RESUME_ID)).is_none());
    assert!(f.ctx.read_response(Id::unique(ACTION_WATCH_ID)).is_none());
    f.hosts.list[0].native.work.as_mut().unwrap().grants.control = true;

    // Active phase with ready=false (e.g. pending admission / unverified live session) keeps
    // Continue here and Watch disabled and shows remediation guidance.
    let w = f.hosts.list[0].native.work.as_mut().unwrap();
    w.phase = WorkSessionPhase::Active;
    w.readiness.ready = false;
    w.readiness.isolation_verified = false;
    w.controller = Some(WorkMember {
        visit_id: 2,
        device: "Surface".into(),
        role: WorkRole::Control,
        is_self: false,
        since_label: "2m ago".into(),
    });
    f.settle();
    assert!(shows(
        &f,
        "Next step: Check Rubylight Console -> Workstations on the PC to verify isolation and grants."
    ));
    assert!(
        !f.ctx
            .read_response(Id::unique(ACTION_HANDOFF_ID))
            .unwrap()
            .enabled()
    );
    assert!(
        !f.ctx
            .read_response(Id::unique(ACTION_WATCH_ID))
            .unwrap()
            .enabled()
    );

    // Another device controlling with ready=true offers Continue here (Handoff) and Watch.
    let w = f.hosts.list[0].native.work.as_mut().unwrap();
    w.readiness.ready = true;
    w.readiness.isolation_verified = true;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_HANDOFF_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Handoff
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_WATCH_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Watch
        }]
    );

    // Self controlling offers Disconnect, Viewer removal, Restore workspace, and Refresh.
    let w = f.hosts.list[0].native.work.as_mut().unwrap();
    w.controller.as_mut().unwrap().is_self = true;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_DISCONNECT_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::Disconnect
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-overview-remove-viewer", 9u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::RemoveViewer { visit_id: 9 }
        }]
    );
    // Recent workspace Restore button is honestly disabled when no live workspace session exists (H8).
    assert!(
        !f.ctx
            .read_response(Id::unique(("work-overview-restore-ws", "ws-dev")))
            .unwrap()
            .enabled()
    );
    assert!(click_id(&mut f, Id::unique(("work-overview-restore-ws", "ws-dev"))).is_empty());
    assert_eq!(
        click_id(&mut f, Id::unique(ACTION_REFRESH_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::RefreshStatus
        }]
    );
}

#[test]
fn restart_and_end_dialogs_focus_cancel_by_default_and_require_explicit_confirmation() {
    let mut f = work_frames(Some(sample_work_state()));
    let host = f.hosts.list[0].id;

    // 1. Restart workstation dialog: never reboots PC, lists affected apps, Cancel default.
    assert!(click_id(&mut f, Id::unique(ACTION_RESTART_ID)).is_empty());
    assert!(matches!(
        f.l.work_ui.dialog.active(),
        Some(WorkDialog::RestartWorkstation { .. })
    ));
    assert!(shows(
        &f,
        "Restarts workstation applications only and never reboots the PC."
    ));
    assert!(shows(&f, "• Code Studio"));
    assert_eq!(focused_id(&f), Some(Id::unique(WORK_DIALOG_CANCEL_ID)));

    // Pressing Enter while Cancel has default focus cancels without emitting RestartConfirmed.
    let _ = f.l.take_work_intents();
    f.press(Key::Enter);
    assert!(!f.l.work_ui.has_open_dialog());
    assert!(f.l.take_work_intents().is_empty());

    // Open again and explicitly click Confirm Restart.
    click_id(&mut f, Id::unique(ACTION_RESTART_ID));
    let intents = click_id(&mut f, Id::unique(WORK_DIALOG_CONFIRM_RESTART_ID));
    assert_eq!(
        intents,
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::RestartConfirmed {
                expected_generation: 42,
                expected_revision: 7,
            }
        }]
    );

    // 2. End workstation dialog: warns about unsaved documents, Cancel default, Escape closes.
    assert!(click_id(&mut f, Id::unique(ACTION_END_ID)).is_empty());
    assert!(matches!(
        f.l.work_ui.dialog.active(),
        Some(WorkDialog::EndWorkstation { .. })
    ));
    assert!(shows(
        &f,
        "Sign out of the workstation session? Unsaved documents will be lost."
    ));
    assert_eq!(focused_id(&f), Some(Id::unique(WORK_DIALOG_CANCEL_ID)));

    // Escape closes only the modal and stays on Work page without emitting EndConfirmed.
    f.press(Key::Escape);
    assert!(!f.l.work_ui.has_open_dialog());
    assert_eq!(f.l.work_host, Some(host));
    assert!(f.l.take_work_intents().is_empty());

    // Open again and explicitly confirm End workstation.
    click_id(&mut f, Id::unique(ACTION_END_ID));
    let intents = click_id(&mut f, Id::unique(WORK_DIALOG_CONFIRM_END_ID));
    assert_eq!(
        intents,
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::EndConfirmed {
                expected_generation: 42,
                expected_revision: 7,
            }
        }]
    );
}

#[test]
fn apps_handoff_task_manager_and_terminal_grant_gating_are_strictly_enforced() {
    let mut f = work_frames(Some(sample_work_state()));
    let host = f.hosts.list[0].id;
    f.l.work_ui.select_tab(WorkTab::Applications);
    f.settle();

    // Terminal grant is false initially: launch button must NOT exist.
    assert!(f.ctx.read_response(Id::unique(OPEN_TERMINAL_ID)).is_none());
    assert!(shows(&f, "Grant required"));

    // Unsafe single-instance app shows refusal reason and disabled launch button emits nothing.
    assert!(shows(
        &f,
        "Single-instance launch refused: Activating this single-instance app would focus the physical PC."
    ));
    let refused_btn = f
        .ctx
        .read_response(Id::unique(("work-app-launch", 103u64)))
        .unwrap();
    assert!(!refused_btn.enabled());
    assert!(click_id(&mut f, Id::unique(("work-app-launch", 103u64))).is_empty());

    // Normal separate-instance launch and pin/shortcut emit typed intents.
    assert_eq!(
        click_id(&mut f, Id::unique(("work-app-launch", 102u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::LaunchApp { app_id: 102 }
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-app-pin", 102u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::TogglePinApp {
                app_id: 102,
                pinned: true,
            }
        }]
    );
    // Shortcuts are honestly disabled when host does not advertise `app_shortcuts` (H8).
    assert!(
        f.ctx
            .read_response(Id::unique(("work-app-shortcut", 102u64)))
            .is_none()
    );
    f.hosts.list[0]
        .native
        .work
        .as_mut()
        .unwrap()
        .capabilities
        .app_shortcuts = true;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(("work-app-shortcut", 102u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::CreateAppShortcut { app_id: 102 }
        }]
    );

    // Transfer opens AppTransfer dialog with Cancel default, offering Separate vs Transfer.
    assert!(click_id(&mut f, Id::unique(("work-app-transfer", 101u64))).is_empty());
    assert_eq!(focused_id(&f), Some(Id::unique(WORK_DIALOG_CANCEL_ID)));
    assert_eq!(
        click_id(&mut f, Id::unique(WORK_DIALOG_SEPARATE_INSTANCE_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::LaunchApp { app_id: 101 }
        }]
    );
    click_id(&mut f, Id::unique(("work-app-transfer", 101u64)));
    assert_eq!(
        click_id(&mut f, Id::unique(WORK_DIALOG_CONFIRM_TRANSFER_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::TransferApp {
                app_id: 101,
                close_original_after_verify: false,
            }
        }]
    );

    // Task manager terminates PID+start-time verified App process; Worker has no terminate control.
    assert!(
        f.ctx
            .read_response(Id::unique((
                "work-proc-terminate",
                4100u32,
                1_700_000_000_500u64
            )))
            .is_none()
    );
    assert_eq!(
        click_id(
            &mut f,
            Id::unique(("work-proc-terminate", 4120u32, 1_700_000_001_000u64))
        ),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::TerminateProcess {
                pid: 4120,
                created_unix_ms: 1_700_000_001_000,
            }
        }]
    );

    // Search filters visible apps.
    assert!(f.ctx.read_response(Id::unique(APP_SEARCH_ID)).is_some());
    f.l.work_ui.app_search = "Notes".into();
    f.settle();
    assert!(
        f.ctx
            .read_response(Id::unique(("work-app-launch", 102u64)))
            .is_some()
    );
    assert!(
        f.ctx
            .read_response(Id::unique(("work-app-launch", 101u64)))
            .is_none()
    );

    // Granting terminal reveals the launcher and emits OpenTerminal.
    f.hosts.list[0]
        .native
        .work
        .as_mut()
        .unwrap()
        .grants
        .terminal = true;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(OPEN_TERMINAL_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::OpenTerminal
        }]
    );
}

#[test]
fn devices_peripherals_and_clipboard_enforce_live_host_grants() {
    let mut f = work_frames(Some(sample_work_state()));
    let host = f.hosts.list[0].id;
    f.l.work_ui.select_tab(WorkTab::Devices);
    f.settle();

    // Recording badge shows for active microphone.
    assert!(shows(&f, "Recording"));

    // Granted Playback device (id 11) toggles and emits TogglePeripheral.
    assert_eq!(
        click_id(&mut f, Id::unique(("work-peripheral-toggle", 11u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::TogglePeripheral {
                peripheral_id: 11,
                class: PeripheralClass::Playback,
                attach: false,
            }
        }]
    );

    // Ungranted USB device (id 13) is disabled and NEVER emits TogglePeripheral.
    let usb_btn = f
        .ctx
        .read_response(Id::unique(("work-peripheral-toggle", 13u64)))
        .unwrap();
    assert!(!usb_btn.enabled());
    assert!(click_id(&mut f, Id::unique(("work-peripheral-toggle", 13u64))).is_empty());

    // Clipboard read is granted; clipboard write is NOT granted.
    assert_eq!(
        click_id(&mut f, Id::unique(CLIPBOARD_READ_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SetClipboardRead(false)
        }]
    );
    assert!(
        !f.ctx
            .read_response(Id::unique(CLIPBOARD_WRITE_ID))
            .unwrap()
            .enabled()
    );
    assert!(click_id(&mut f, Id::unique(CLIPBOARD_WRITE_ID)).is_empty());

    // Notifications and remember-identities opt-in emit typed intents.
    assert_eq!(
        click_id(&mut f, Id::unique(NOTIFICATIONS_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SetNotifications(true)
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(REMEMBER_IDENTITIES_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SetRememberIdentitiesOptIn(false)
        }]
    );
}

#[test]
fn clipboard_transfer_resume_requires_directional_clipboard_and_files_grants_in_ui() {
    let mut work = sample_work_state();
    work.grants.clipboard_read = true;
    work.grants.clipboard_write = false;
    work.grants.files_read = true;
    work.grants.files_write = false;
    work.transfers = vec![
        WorkFileTransfer {
            transfer_id: 91,
            name: "clip-download.bin".into(),
            direction: TransferDirection::Download,
            origin: TransferOrigin::Clipboard,
            bytes_done: 1,
            bytes_total: 2,
            status: TransferStatus::PausedResumable,
            integrity_verified: false,
            requires_fresh_consent: true,
            detail: None,
        },
        WorkFileTransfer {
            transfer_id: 92,
            name: "clip-upload.bin".into(),
            direction: TransferDirection::Upload,
            origin: TransferOrigin::Clipboard,
            bytes_done: 1,
            bytes_total: 2,
            status: TransferStatus::PausedResumable,
            integrity_verified: false,
            requires_fresh_consent: true,
            detail: None,
        },
        WorkFileTransfer {
            transfer_id: 93,
            name: "direct-upload.bin".into(),
            direction: TransferDirection::Upload,
            origin: TransferOrigin::Direct,
            bytes_done: 1,
            bytes_total: 2,
            status: TransferStatus::PausedResumable,
            integrity_verified: false,
            requires_fresh_consent: true,
            detail: None,
        },
    ];
    let mut f = work_frames(Some(work.clone()));
    let host = f.hosts.list[0].id;
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-resume", 91u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ResumeTransfer { transfer_id: 91 }
        }]
    );
    for id in [92u64, 93u64] {
        assert!(
            !f.ctx
                .read_response(Id::unique(("work-files-resume", id)))
                .unwrap()
                .enabled()
        );
        assert!(click_id(&mut f, Id::unique(("work-files-resume", id))).is_empty());
    }
    assert!(shows(
        &f,
        "To send clipboard files, connect with Clipboard write and Files write enabled."
    ));

    // Files write alone still cannot unlock clipboard upload; both directional grants are needed.
    work.grants.clipboard_write = true;
    work.grants.files_write = false;
    let mut f = work_frames(Some(work.clone()));
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert!(
        !f.ctx
            .read_response(Id::unique(("work-files-resume", 92u64)))
            .unwrap()
            .enabled()
    );
    assert!(shows(
        &f,
        "To send clipboard files, connect with Clipboard write and Files write enabled."
    ));
    work.grants.files_write = true;
    let mut f = work_frames(Some(work.clone()));
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-resume", 92u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ResumeTransfer { transfer_id: 92 }
        }]
    );

    // Clipboard download requires Clipboard read together with Files read.
    work.grants.clipboard_read = false;
    let mut f = work_frames(Some(work.clone()));
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert!(
        !f.ctx
            .read_response(Id::unique(("work-files-resume", 91u64)))
            .unwrap()
            .enabled()
    );
    assert!(shows(
        &f,
        "To receive clipboard files, connect with Clipboard read and Files read enabled."
    ));
    work.grants.clipboard_read = true;
    work.grants.files_read = false;
    let mut f = work_frames(Some(work));
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert!(
        !f.ctx
            .read_response(Id::unique(("work-files-resume", 91u64)))
            .unwrap()
            .enabled()
    );
    assert!(shows(
        &f,
        "To receive clipboard files, connect with Clipboard read and Files read enabled."
    ));
}

#[test]
fn displays_files_and_performance_sub_views_emit_typed_intents_and_enforce_constraints() {
    let mut work = sample_work_state();
    // Enable host-backed multi-display/quality/resource controls in this interaction test
    // (honest disabled defaults are verified separately below).
    work.capabilities.multi_display = true;
    work.capabilities.saved_layouts = true;
    work.capabilities.host_quality_controls = true;
    work.capabilities.host_resource_controls = true;
    work.viewers.clear();
    work.displays.push(WorkDisplayEntry {
        id: 2,
        label: "Work 2".into(),
        x: 2560,
        y: 0,
        width: 1080,
        height: 1920,
        scale_pct: 125,
        orientation: DisplayOrientation::Portrait,
        primary: false,
        refresh_hz: 60,
    });
    let mut f = work_frames(Some(work));
    let host = f.hosts.list[0].id;

    // 1. Displays sub-view
    f.l.work_ui.select_tab(WorkTab::Displays);
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(MATCH_CLIENT_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::MatchClientMonitors
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-displays-switch", 2u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SelectActiveDisplay { display_id: 2 }
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-displays-layout", "single-desk"))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ApplySavedLayout {
                layout_id: "single-desk".into()
            }
        }]
    );
    // Cycle display 1 scale & set display 2 primary, then Apply.
    click_id(&mut f, Id::unique(("work-display-scale", 1u64)));
    click_id(&mut f, Id::unique(("work-display-primary", 2u64)));
    let apply_intents = click_id(&mut f, Id::unique(APPLY_DISPLAYS_ID));
    assert_eq!(apply_intents.len(), 1);
    match &apply_intents[0].intent {
        WorkIntent::ApplyDisplays {
            expected_revision,
            displays,
        } => {
            assert_eq!(*expected_revision, 7);
            assert_eq!(displays[0].scale_pct, 125);
            assert!(!displays[0].primary && displays[1].primary);
        }
        other => panic!("unexpected intent: {other:?}"),
    }

    // 2. Files sub-view
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-accept-offer", 55u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::AcceptFileOffer { offer_id: 55 }
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-browse-folder", "proj"))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::BrowseSharedFolder {
                folder_id: "proj".into()
            }
        }]
    );
    // Mounts grant & drive_mounts capability are false -> mount button disabled & emits nothing.
    assert!(
        !f.ctx
            .read_response(Id::unique(("work-files-toggle-mount", "drive-d")))
            .unwrap()
            .enabled()
    );
    assert!(click_id(&mut f, Id::unique(("work-files-toggle-mount", "drive-d"))).is_empty());
    // Download transfer 77 has files_read grant -> Consent & resume emits ResumeTransfer.
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-resume", 77u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ResumeTransfer { transfer_id: 77 }
        }]
    );
    // Upload transfer 78 lacks files_write grant -> disabled & emits nothing, while Cancel works.
    assert!(
        !f.ctx
            .read_response(Id::unique(("work-files-resume", 78u64)))
            .unwrap()
            .enabled()
    );
    assert!(click_id(&mut f, Id::unique(("work-files-resume", 78u64))).is_empty());
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-cancel", 78u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::CancelTransfer { transfer_id: 78 }
        }]
    );

    // 3. Performance sub-view
    f.l.work_ui.select_tab(WorkTab::Performance);
    f.settle();
    assert!(shows(&f, "Workstation session scope"));
    assert!(shows(&f, "Incompatible"));
    // Lossless desktop is incompatible -> disabled and NEVER emits SetQualityMode(LosslessDesktop).
    assert!(
        !f.ctx
            .read_response(Id::unique(WorkQualityMode::LosslessDesktop.key()))
            .unwrap()
            .enabled()
    );
    assert!(click_id(&mut f, Id::unique(WorkQualityMode::LosslessDesktop.key())).is_empty());

    assert_eq!(
        click_id(
            &mut f,
            Id::unique(WorkQualityMode::Drawing3dLowLatency.key())
        ),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SetQualityMode(WorkQualityMode::Drawing3dLowLatency)
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(BATTERY_SAVER_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SetBatterySaver(true)
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(WorkResourceProfile::Custom.key())),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SetResourceProfile(WorkResourceProfile::Custom)
        }]
    );
    // Switch host state to Custom and verify ApplyCustomResourceCaps strips unenforced GPU cap.
    f.hosts.list[0]
        .native
        .work
        .as_mut()
        .unwrap()
        .resource_profile = WorkResourceProfile::Custom;
    f.settle();
    let cap_intents = click_id(&mut f, Id::unique(APPLY_CAPS_ID));
    assert_eq!(
        cap_intents,
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ApplyCustomResourceCaps(CustomResourceCaps {
                cpu_cap_pct: 60,
                bandwidth_mbps: 45,
                max_fps: 60,
                gpu_cap_pct: None,
                can_enforce_gpu_cap: false,
            })
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(RUN_DIAGNOSTICS_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::RunConnectionDiagnostics
        }]
    );
}

#[test]
fn subnav_supports_keyboard_arrow_navigation_across_all_work_tabs() {
    let mut f = work_frames(Some(sample_work_state()));
    assert_eq!(f.l.work_ui.tab, WorkTab::Overview);

    f.ctx
        .memory_mut(|m| m.request_focus(Id::unique(WorkTab::Overview.key())));
    f.settle();

    for expected in [
        WorkTab::Applications,
        WorkTab::Displays,
        WorkTab::Devices,
        WorkTab::Files,
        WorkTab::Performance,
        WorkTab::Overview,
    ] {
        f.press(Key::ArrowRight);
        assert_eq!(f.l.work_ui.tab, expected);
        assert_eq!(focused_id(&f), Some(Id::unique(expected.key())));
    }
    f.press(Key::ArrowLeft);
    assert_eq!(f.l.work_ui.tab, WorkTab::Performance);
}

#[test]
fn handoff_needs_an_unattached_requester_or_the_current_controller() {
    let mut work = sample_work_state();
    assert!(WorkToolbarState::from(&work).can_handoff);
    work.controller.as_mut().unwrap().is_self = false;
    assert!(WorkToolbarState::from(&work).can_handoff);
    work.viewers[0].is_self = true;
    assert!(
        WorkToolbarState::from(&work).can_handoff,
        "a viewer row marker must not override the authoritative local ticket role"
    );
    work.viewers[0].is_self = false;
    work.local_role = WorkRole::Viewer;
    assert!(!WorkToolbarState::from(&work).can_handoff);
    work.local_role = WorkRole::Control;
    work.controller = None;
    assert!(WorkToolbarState::from(&work).can_handoff);
    work.phase = WorkSessionPhase::Detached;
    assert!(!WorkToolbarState::from(&work).can_handoff);
}

#[test]
fn compact_toolbar_auto_hides_keeps_input_release_reachable_and_confirms_lifecycle_actions() {
    crate::theme::own_palette();
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    let mut toolbar = WorkToolbar::default();
    let state = WorkToolbarState::from(&sample_work_state());
    let mut time = 0.0;

    let run = |ctx: &egui::Context,
               toolbar: &mut WorkToolbar,
               state: &WorkToolbarState,
               time: &mut f64,
               events: Vec<egui::Event>|
     -> (Vec<WorkIntent>, Vec<String>) {
        *time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
            time: Some(*time),
            events,
            focused: true,
            ..Default::default()
        };
        let mut intents = Vec::new();
        let output = ctx.run_ui(input, |_| {
            intents = toolbar.show(ctx, state);
        });
        let mut drawn = Vec::new();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut drawn);
        }
        let mut delta = output.textures_delta;
        delta.clear();
        (intents, drawn)
    };

    // Initially collapsed (auto-hidden), yet Release input and Reveal remain directly reachable.
    let (intents, _) = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    assert!(intents.is_empty());
    assert!(!toolbar.is_expanded(time));
    assert!(ctx.read_response(Id::unique(TOOLBAR_REVEAL_ID)).is_some());
    let release_rect = ctx
        .read_response(Id::unique(TOOLBAR_RELEASE_INPUT_ID))
        .expect("release input must remain reachable while collapsed")
        .rect;

    // Clicking Release input while collapsed immediately emits WorkIntent::ReleaseInput.
    let _ = run(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        vec![egui::Event::PointerMoved(release_rect.center())],
    );
    let _ = run(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        vec![egui::Event::PointerButton {
            pos: release_rect.center(),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    let (intents, _) = run(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        vec![egui::Event::PointerButton {
            pos: release_rect.center(),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert_eq!(intents, vec![WorkIntent::ReleaseInput]);

    // Programmatic keyboard/controller reveal expands the toolbar and focuses Release input.
    toolbar.reveal(time);
    let (_, drawn) = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    assert!(toolbar.is_expanded(time));
    assert!(drawn.iter().any(|t| t == "Sharing"));
    assert!(drawn.iter().any(|t| t == "Recording"));
    assert!(
        drawn
            .iter()
            .any(|t| t == "Disconnect leaves work running on the PC.")
    );
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(Id::unique(TOOLBAR_RELEASE_INPUT_ID))
    );

    // Pressing Enter while Release input is focused emits ReleaseInput via keyboard/controller.
    let (intents, _) = run(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        tap_key(Key::Enter).to_vec(),
    );
    assert_eq!(intents, vec![WorkIntent::ReleaseInput]);

    // Helper to click a toolbar button by Id.
    let click_tb = |ctx: &egui::Context,
                    toolbar: &mut WorkToolbar,
                    state: &WorkToolbarState,
                    time: &mut f64,
                    id: Id|
     -> (Vec<WorkIntent>, Vec<String>) {
        let pos = ctx
            .read_response(id)
            .expect("toolbar widget exists")
            .rect
            .center();
        let _ = run(
            ctx,
            toolbar,
            state,
            time,
            vec![egui::Event::PointerMoved(pos)],
        );
        let _ = run(
            ctx,
            toolbar,
            state,
            time,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        run(
            ctx,
            toolbar,
            state,
            time,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        )
    };

    // Pin toolbar, switch presentation, open viewers & remove viewer, handoff, disconnect.
    click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_PIN_ID),
    );
    assert!(toolbar.pinned);
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_MODE_APPS_ID),
    );
    assert_eq!(
        intents,
        vec![WorkIntent::SwitchPresentation(PresentationMode::AppWindows)]
    );
    let _ = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_VIEWERS_ID),
    );
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(("work-toolbar-remove-viewer", 9u64)),
    );
    assert_eq!(intents, vec![WorkIntent::RemoveViewer { visit_id: 9 }]);
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_HANDOFF_ID),
    );
    assert!(intents.is_empty());
    assert!(toolbar.has_open_dialog());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(Id::unique(TOOLBAR_HANDOFF_CANCEL_ID))
    );
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_HANDOFF_CONFIRM_ID),
    );
    assert_eq!(intents, vec![WorkIntent::Handoff]);
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_DISCONNECT_ID),
    );
    assert_eq!(intents, vec![WorkIntent::Disconnect]);

    // Restart & End from toolbar require confirmation dialogs with Cancel focused by default.
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_RESTART_ID),
    );
    assert!(intents.is_empty());
    assert!(toolbar.has_open_dialog());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(Id::unique(WORK_DIALOG_CANCEL_ID))
    );
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(WORK_DIALOG_CONFIRM_RESTART_ID),
    );
    assert_eq!(
        intents,
        vec![WorkIntent::RestartConfirmed {
            expected_generation: 42,
            expected_revision: 7,
        }]
    );

    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_END_ID),
    );
    assert!(intents.is_empty());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    let (intents, _) = click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(WORK_DIALOG_CONFIRM_END_ID),
    );
    assert_eq!(
        intents,
        vec![WorkIntent::EndConfirmed {
            expected_generation: 42,
            expected_revision: 7,
        }]
    );

    // Unpinning and advancing time past auto_hide_delay_secs auto-hides the toolbar again.
    click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_PIN_ID),
    );
    click_tb(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        Id::unique(TOOLBAR_VIEWERS_ID),
    );
    ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    time += toolbar.auto_hide_delay_secs + 1.0;
    let _ = run(
        &ctx,
        &mut toolbar,
        &state,
        &mut time,
        vec![egui::Event::PointerMoved(pos2(640.0, 500.0))],
    );
    assert!(!toolbar.is_expanded(time));
}

fn rich_work_preview_state() -> WorkHostState {
    let mut work = sample_work_state();
    // V3: Honest 8.0 single-panel host preview with localized default readiness/diagnostics,
    // real unavailable-capability badges, single primary display at (0, 0), proper peripheral
    // classes (USB = 3D SpaceMouse, SecurityKey = YubiKey 5C NFC), and write-only share example.
    work.readiness.checks.clear();
    work.readiness.session_provider.clear();
    work.grants.terminal = true;
    work.grants.clipboard_write = true;
    work.grants.files_write = true;
    work.grants.mounts = false;
    work.grants.peripherals.insert(PeripheralClass::Usb);
    work.grants.peripherals.insert(PeripheralClass::Tablet);
    work.grants.peripherals.insert(PeripheralClass::SecurityKey);
    work.presentation = PresentationMode::AppWindows;
    work.controller.as_mut().unwrap().since_label = "Connected".into();
    work.viewers[0].since_label = "Connected".into();
    work.viewer_choices = crate::ui::work::ViewerChoices::Devices(
        [("Tablet", false), ("Office laptop", true)]
            .into_iter()
            .enumerate()
            .map(
                |(index, (name, invited))| rubylight_native_api::workstation::ViewerInvitee {
                    name: name.into(),
                    invited,
                    device: format!("preview-device-{index}"),
                },
            )
            .collect(),
    );
    work.device_settings.clipboard_write_enabled = true;
    work.recent_workspaces = vec![
        RecentWorkspaceSummary {
            key: "ws-dev".into(),
            name: "Rust Backend".into(),
            template: Template::Development,
            apps: 3,
            displays: 1,
        },
        RecentWorkspaceSummary {
            key: "ws-design".into(),
            name: "Design Review".into(),
            template: Template::Creative,
            apps: 2,
            displays: 1,
        },
        RecentWorkspaceSummary {
            key: "ws-docs".into(),
            name: "Quarterly Docs".into(),
            template: Template::Office,
            apps: 2,
            displays: 1,
        },
    ];
    work.apps.push(WorkAppEntry {
        app_id: 104,
        name: "Krita Studio".into(),
        category: "Creative".into(),
        pinned: true,
        state: AppLaunchState::Running,
        presentation: Some(1),
        handoff: AppHandoffPolicy::SeparateInstanceOnly,
        can_create_shortcut: false,
    });
    work.peripherals.push(WorkPeripheralDevice {
        id: 14,
        class: PeripheralClass::Tablet,
        name: "Wacom Intuos Pro".into(),
        attached: true,
        active_recording: false,
        remembered: true,
    });
    work.peripherals.push(WorkPeripheralDevice {
        id: 15,
        class: PeripheralClass::SecurityKey,
        name: "YubiKey 5C NFC".into(),
        attached: true,
        active_recording: false,
        remembered: false,
    });
    work.shared_folders = vec![
        WorkSharedFolder {
            id: "1".into(),
            share_id: 1,
            name: "Projects".into(),
            read_only: false,
            mounted: false,
        },
        WorkSharedFolder {
            id: "2".into(),
            share_id: 2,
            name: "Design Assets".into(),
            read_only: true,
            mounted: false,
        },
    ];
    work.file_browser = WorkFileBrowserState {
        active_share_id: Some(1),
        active_share_name: "Projects".into(),
        active_share_read_only: false,
        breadcrumbs: vec![WorkBrowseBreadcrumb {
            entry_id: Some(10),
            label: "releases".into(),
        }],
        entries: vec![
            WorkBrowseEntry {
                entry_id: 11,
                name: "wave-19".into(),
                is_dir: true,
                size_bytes: 0,
                version: 1,
                modified_label: "2026-12-17".into(),
                has_sha256: false,
            },
            WorkBrowseEntry {
                entry_id: 12,
                name: "architecture-spec.pdf".into(),
                is_dir: false,
                size_bytes: 4_820_992,
                version: 3,
                modified_label: "2026-12-17 18:40".into(),
                has_sha256: true,
            },
            WorkBrowseEntry {
                entry_id: 13,
                name: "release-notes.md".into(),
                is_dir: false,
                size_bytes: 18_432,
                version: 2,
                modified_label: "2026-12-17 19:05".into(),
                has_sha256: true,
            },
        ],
        next_cursor: Some("page-2".into()),
        loading: false,
        error: None,
        policy_revision: 5,
    };
    work.transfers = vec![
        WorkFileTransfer {
            transfer_id: 76,
            name: "build-artifacts.zip".into(),
            direction: TransferDirection::Download,
            origin: TransferOrigin::Direct,
            bytes_done: 18 * 1024 * 1024,
            bytes_total: 24 * 1024 * 1024,
            status: TransferStatus::InProgress,
            integrity_verified: false,
            requires_fresh_consent: false,
            detail: None,
        },
        WorkFileTransfer {
            transfer_id: 77,
            name: "archive.tar.zst".into(),
            direction: TransferDirection::Download,
            origin: TransferOrigin::Direct,
            bytes_done: 512 * 1024,
            bytes_total: 2 * 1024 * 1024,
            status: TransferStatus::PausedResumable,
            integrity_verified: false,
            requires_fresh_consent: true,
            detail: None,
        },
        WorkFileTransfer {
            transfer_id: 78,
            name: "design-mockups.png".into(),
            direction: TransferDirection::Upload,
            origin: TransferOrigin::Direct,
            bytes_done: 3 * 1024 * 1024,
            bytes_total: 3 * 1024 * 1024,
            status: TransferStatus::CompletedVerified,
            integrity_verified: true,
            requires_fresh_consent: false,
            detail: None,
        },
    ];
    work
}

#[test]
fn desktop_presentation_switch_confirms_when_viewers_watch_and_switches_cleanly_otherwise() {
    let mut work = rich_work_preview_state();
    work.presentation = PresentationMode::AppWindows;
    let mut f = work_frames(Some(work));
    let host = f.hosts.list[0].id;

    // Overview: clicking Full Desktop while viewers are attached opens confirmation dialog with Cancel focused.
    assert!(click_id(&mut f, Id::unique(OVERVIEW_MODE_DESKTOP_ID)).is_empty());
    assert!(matches!(
        f.l.work_ui.dialog.active(),
        Some(WorkDialog::ConfirmDesktopSharing {
            viewer_count: 1,
            expected_generation: 42,
            expected_revision: 7,
            ..
        })
    ));
    assert_eq!(focused_id(&f), Some(Id::unique(WORK_DIALOG_CANCEL_ID)));
    assert_eq!(
        click_id(&mut f, Id::unique(WORK_DIALOG_CONFIRM_DESKTOP_SHARING_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ConfirmDesktopSwitch {
                target: PresentationMode::Desktop,
                expected_generation: 42,
                expected_revision: 7,
                viewer_visit_ids: vec![9],
                reauthorize_viewers: false,
            },
        }]
    );

    // B5: ConfirmDesktopSharing ALSO exposes explicit "Keep & reauthorize listed viewers"
    // (`reauthorize_viewers: true`) alongside "Disconnect viewers & switch"!
    assert!(click_id(&mut f, Id::unique(OVERVIEW_MODE_DESKTOP_ID)).is_empty());
    assert!(matches!(
        f.l.work_ui.dialog.active(),
        Some(WorkDialog::ConfirmDesktopSharing {
            viewer_count: 1,
            ..
        })
    ));
    assert_eq!(focused_id(&f), Some(Id::unique(WORK_DIALOG_CANCEL_ID)));
    assert_eq!(
        click_id(
            &mut f,
            Id::unique(WORK_DIALOG_REAUTHORIZE_DESKTOP_SHARING_ID)
        ),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ConfirmDesktopSwitch {
                target: PresentationMode::Desktop,
                expected_generation: 42,
                expected_revision: 7,
                viewer_visit_ids: vec![9],
                reauthorize_viewers: true,
            },
        }]
    );

    // Applications tab: same safety confirmation when viewers are watching.
    f.l.work_ui.select_tab(WorkTab::Applications);
    f.settle();
    assert!(click_id(&mut f, Id::unique(APPS_MODE_DESKTOP_ID)).is_empty());
    assert!(matches!(
        f.l.work_ui.dialog.active(),
        Some(WorkDialog::ConfirmDesktopSharing { .. })
    ));
    f.press(Key::Escape);
    assert!(!f.l.work_ui.has_open_dialog());

    // Without viewers, switching to Full Desktop emits directly without modal friction.
    f.hosts.list[0]
        .native
        .work
        .as_mut()
        .unwrap()
        .viewers
        .clear();
    f.l.work_ui.select_tab(WorkTab::Overview);
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(OVERVIEW_MODE_DESKTOP_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SwitchPresentation(PresentationMode::Desktop),
        }]
    );
    f.hosts.list[0].native.work.as_mut().unwrap().presentation = PresentationMode::Desktop;
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(OVERVIEW_MODE_APPS_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::SwitchPresentation(PresentationMode::AppWindows),
        }]
    );
}

#[test]
fn displays_arrangement_editor_devices_mic_mute_and_files_browser_emit_typed_intents() {
    let mut f = work_frames(Some(rich_work_preview_state()));
    let host = f.hosts.list[0].id;

    // 1. Displays (M1): single-panel Decision 1A notice shown, resolution & orientation swap cleanly!
    f.l.work_ui.select_tab(WorkTab::Displays);
    f.settle();
    assert!(shows(
        &f,
        "This workstation host supports one primary virtual display at origin (0, 0). Multi-monitor layouts are not available on this host yet."
    ));
    click_id(&mut f, Id::unique(("work-display-resolution", 1u64)));
    click_id(&mut f, Id::unique(("work-display-rotate", 1u64)));
    let apply = click_id(&mut f, Id::unique(APPLY_DISPLAYS_ID));
    assert_eq!(apply.len(), 1);
    match &apply[0].intent {
        WorkIntent::ApplyDisplays { displays, .. } => {
            assert_eq!(displays.len(), 1);
            // Cycling from 2560x1440 -> 3840x2160 Landscape, then rotating to Portrait swaps to 2160x3840!
            assert_eq!((displays[0].width, displays[0].height), (2160, 3840));
            assert_eq!(displays[0].orientation, DisplayOrientation::Portrait);
            assert_eq!((displays[0].x, displays[0].y), (0, 0));
            assert!(displays[0].primary);
            assert!(displays[0].width.is_multiple_of(2));
        }
        other => panic!("unexpected intent: {other:?}"),
    }

    // 2. Devices: mute toggle & RGBA image capability badge.
    f.l.work_ui.select_tab(WorkTab::Devices);
    f.settle();
    assert!(shows(&f, "RGBA images · 32 MiB"));
    assert!(shows(&f, "Sharing active"));
    assert_eq!(
        click_id(&mut f, Id::unique(MIC_MUTE_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::ToggleMicrophoneMute,
        }]
    );

    // 3. Files: refresh shares, navigate folder, download, upload, load more, and pause transfer.
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert_eq!(
        click_id(&mut f, Id::unique(FILES_REFRESH_SHARES_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::RefreshSharedFolders,
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-open-dir", 11u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::BrowseDirectory {
                share_id: 1,
                parent_entry: Some(11),
                cursor: None,
            },
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-download", 12u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::DownloadSharedFile {
                share_id: 1,
                entry_id: 12,
                name: "architecture-spec.pdf".into(),
            },
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(FILES_UPLOAD_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::UploadFilesToShare {
                share_id: 1,
                parent_entry: Some(10),
            },
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(FILES_LOAD_MORE_ID)),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::BrowseDirectory {
                share_id: 1,
                parent_entry: Some(10),
                cursor: Some("page-2".into()),
            },
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-pause", 76u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::PauseTransfer { transfer_id: 76 },
        }]
    );
}

#[test]
fn toolbar_quick_access_mic_mute_and_desktop_sharing_confirmation_work() {
    crate::theme::own_palette();
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    let mut toolbar = WorkToolbar::default();
    let work = rich_work_preview_state();
    let state = WorkToolbarState::from(&work);
    assert_eq!(state.input_release_shortcut, "Ctrl+Alt+Shift+R");
    assert!(state.mic_active);
    assert!(state.playback_active);
    assert!(state.clipboard_active);
    assert_eq!(state.active_transfers, 2);

    let mut time = 0.0;
    toolbar.pinned = true;
    let run = |ctx: &egui::Context,
               toolbar: &mut WorkToolbar,
               state: &WorkToolbarState,
               time: &mut f64,
               events: Vec<egui::Event>|
     -> Vec<WorkIntent> {
        *time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
            time: Some(*time),
            events,
            focused: true,
            ..Default::default()
        };
        let mut intents = Vec::new();
        let output = ctx.run_ui(input, |_| {
            intents = toolbar.show(ctx, state);
        });
        let mut delta = output.textures_delta;
        delta.clear();
        intents
    };
    let click_tb = |ctx: &egui::Context,
                    toolbar: &mut WorkToolbar,
                    state: &WorkToolbarState,
                    time: &mut f64,
                    id: Id|
     -> Vec<WorkIntent> {
        let pos = ctx
            .read_response(id)
            .unwrap_or_else(|| panic!("toolbar widget {id:?} missing"))
            .rect
            .center();
        let _ = run(
            ctx,
            toolbar,
            state,
            time,
            vec![egui::Event::PointerMoved(pos)],
        );
        let _ = run(
            ctx,
            toolbar,
            state,
            time,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        run(
            ctx,
            toolbar,
            state,
            time,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        )
    };

    for _ in 0..4 {
        let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    }
    assert_eq!(
        click_tb(
            &ctx,
            &mut toolbar,
            &state,
            &mut time,
            Id::unique(TOOLBAR_MIC_MUTE_ID)
        ),
        vec![WorkIntent::ToggleMicrophoneMute]
    );
    assert_eq!(
        click_tb(
            &ctx,
            &mut toolbar,
            &state,
            &mut time,
            Id::unique(TOOLBAR_FILES_ID)
        ),
        vec![WorkIntent::OpenWorkTab(WorkTab::Files)]
    );
    assert_eq!(
        click_tb(
            &ctx,
            &mut toolbar,
            &state,
            &mut time,
            Id::unique(TOOLBAR_CLIPBOARD_ID)
        ),
        vec![WorkIntent::OpenWorkTab(WorkTab::Devices)]
    );

    // Switching from AppWindows to Desktop while viewers are attached triggers ConfirmDesktopSharing.
    assert!(
        click_tb(
            &ctx,
            &mut toolbar,
            &state,
            &mut time,
            Id::unique(TOOLBAR_MODE_DESKTOP_ID)
        )
        .is_empty()
    );
    assert!(matches!(
        toolbar.active_dialog(),
        Some(WorkDialog::ConfirmDesktopSharing {
            viewer_count: 1,
            ..
        })
    ));
    for _ in 0..3 {
        let _ = run(&ctx, &mut toolbar, &state, &mut time, Vec::new());
    }
    assert_eq!(
        click_tb(
            &ctx,
            &mut toolbar,
            &state,
            &mut time,
            Id::unique(WORK_DIALOG_CONFIRM_DESKTOP_SHARING_ID)
        ),
        vec![WorkIntent::ConfirmDesktopSwitch {
            target: PresentationMode::Desktop,
            expected_generation: 42,
            expected_revision: 7,
            viewer_visit_ids: vec![9],
            reauthorize_viewers: false,
        }]
    );
}

#[test]
fn v2_toolbar_48dp_targets_progress_bar_contrast_and_h7_write_only_share_upload() {
    use crate::config::Theme;

    // 1. V2: Every interactive toolbar button meets >= 48dp hit target height.
    crate::theme::own_palette();
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    let mut toolbar = WorkToolbar::default();
    toolbar.pinned = true;
    let state = WorkToolbarState::from(&rich_work_preview_state());
    let mut now = 0.0;
    for _ in 0..4 {
        now += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
            time: Some(now),
            focused: true,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |_| {
            let _ = toolbar.show(&ctx, &state);
        });
        output.textures_delta.clear();
    }
    for id_key in [
        TOOLBAR_RELEASE_INPUT_ID,
        TOOLBAR_MODE_DESKTOP_ID,
        TOOLBAR_MODE_APPS_ID,
        TOOLBAR_MIC_MUTE_ID,
        TOOLBAR_FILES_ID,
        TOOLBAR_CLIPBOARD_ID,
        TOOLBAR_VIEWERS_ID,
        TOOLBAR_HANDOFF_ID,
        TOOLBAR_DISCONNECT_ID,
        TOOLBAR_RESTART_ID,
        TOOLBAR_END_ID,
        TOOLBAR_PIN_ID,
    ] {
        let rect = ctx
            .read_response(Id::unique(id_key))
            .unwrap_or_else(|| panic!("toolbar button {id_key} missing"))
            .rect;
        assert!(
            rect.height() >= 48.0 - 0.1,
            "toolbar button {id_key} height {}dp must be >= 48dp",
            rect.height()
        );
    }

    // 2. V2: Transfer progress bar fill-vs-track WCAG contrast >= 3.0:1 across all 4 themes!
    fn rel_lum(c: egui::Color32) -> f64 {
        let lin = |u: u8| {
            let s = f64::from(u) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }
    fn contrast(a: egui::Color32, b: egui::Color32) -> f64 {
        let la = rel_lum(a);
        let lb = rel_lum(b);
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }
    for (label, theme, hc) in [
        ("Night", Theme::Dark, false),
        ("Day", Theme::Light, false),
        ("OLED", Theme::Oled, false),
        ("HighContrast", Theme::Dark, true),
    ] {
        let look = crate::theme::Look::of(theme, false, hc);
        crate::theme::own_look(look);
        let (track, fill, _border) = transfer_progress_bar_colors();
        let ratio = contrast(fill, track);
        assert!(
            ratio >= 3.0,
            "{label} progress bar fill-vs-track contrast {ratio:.2}:1 must be >= 3.0:1"
        );
    }
    crate::theme::own_palette();

    // 3. H7: Write-only share (files_write = true, files_read = false) exposes direct Upload button!
    let mut wo = sample_work_state();
    wo.grants.files_read = false;
    wo.grants.files_write = true;
    wo.shared_folders = vec![WorkSharedFolder {
        id: "drop".into(),
        share_id: 9,
        name: "Incoming Drop".into(),
        read_only: false,
        mounted: false,
    }];
    let mut f = work_frames(Some(wo));
    let host = f.hosts.list[0].id;
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();
    assert!(
        f.ctx
            .read_response(Id::unique(("work-files-browse-folder", "drop")))
            .is_none(),
        "write-only share must not offer Browse when files_read is false"
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-upload-share", 9u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::UploadFilesToShare {
                share_id: 9,
                parent_entry: None,
            },
        }]
    );
}

#[test]
fn m2_overview_readiness_badge_requires_controller_grant_and_bound_channel() {
    // 1. Capability + grant + controller WITHOUT bound WebAuthn channel MUST NOT say ready!
    let mut work = sample_work_state();
    work.readiness.checks.clear();
    work.readiness.isolation_verified = true;
    work.readiness.webauthn_channel_bound = false;
    work.capabilities.security_key = true;
    work.grants.peripherals.insert(PeripheralClass::SecurityKey);
    let mut f = work_frames(Some(work.clone()));
    f.l.work_ui.select_tab(WorkTab::Overview);
    f.settle();
    assert!(
        shows(&f, "Pending controller channel negotiation"),
        "unbound controller must report pending channel negotiation, not ready"
    );
    assert!(
        !shows(&f, "Isolated child channel ready"),
        "capability alone must NEVER render green 'Isolated child channel ready'"
    );

    // 2. View-only role reports controller required.
    let mut viewer_work = work.clone();
    viewer_work.grants.control = false;
    viewer_work.grants.view = true;
    viewer_work.local_role = WorkRole::Viewer;
    viewer_work.controller = Some(WorkMember {
        visit_id: 2,
        device: "OtherPC".into(),
        role: WorkRole::Control,
        is_self: false,
        since_label: "Connected".into(),
    });
    viewer_work.viewers.push(WorkMember {
        visit_id: 1,
        device: "ThinkPad (this device)".into(),
        role: WorkRole::Viewer,
        is_self: true,
        since_label: "Connected".into(),
    });
    let mut f_viewer = work_frames(Some(viewer_work));
    f_viewer.l.work_ui.select_tab(WorkTab::Overview);
    f_viewer.settle();
    assert!(shows(&f_viewer, "View-only · controller required"));
    assert!(!shows(&f_viewer, "Isolated child channel ready"));

    // 3. Missing security_key peripheral grant reports Not granted for this device.
    let mut ungranted = work.clone();
    ungranted
        .grants
        .peripherals
        .remove(&PeripheralClass::SecurityKey);
    let mut f_ungranted = work_frames(Some(ungranted));
    f_ungranted.l.work_ui.select_tab(WorkTab::Overview);
    f_ungranted.settle();
    assert!(shows(&f_ungranted, "Not granted for this device"));
    assert!(!shows(&f_ungranted, "Isolated child channel ready"));

    // 4. Controller + grant + capability + verified bound channel reports ready!
    let mut bound = work;
    bound.readiness.webauthn_channel_bound = true;
    let mut f_bound = work_frames(Some(bound));
    f_bound.l.work_ui.select_tab(WorkTab::Overview);
    f_bound.settle();
    assert!(shows(&f_bound, "Isolated child channel ready"));
}

#[test]
fn clipboard_file_upload_requires_both_live_grants_and_emits_explicit_user_intent() {
    let mut work = sample_work_state();
    work.grants.clipboard_write = false;
    work.grants.files_write = true;
    let mut f = work_frames(Some(work.clone()));
    let host = f.hosts.list[0].id;
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();

    let upload_id = Id::unique(FILES_CLIPBOARD_UPLOAD_ID);
    assert!(shows(&f, "Send file via clipboard"));
    assert!(shows(&f, "Requires Clipboard write grant on the PC."));
    assert!(!f.ctx.read_response(upload_id).unwrap().enabled());
    assert!(click_id(&mut f, upload_id).is_empty());

    work.grants.clipboard_write = true;
    work.grants.files_write = false;
    f.hosts.list[0].native.work = Some(work.clone());
    f.settle();
    assert!(shows(
        &f,
        "Uploading files requires the Files write grant on this PC."
    ));
    assert!(!f.ctx.read_response(upload_id).unwrap().enabled());
    assert!(click_id(&mut f, upload_id).is_empty());

    work.grants.files_write = true;
    f.hosts.list[0].native.work = Some(work);
    f.settle();
    assert!(f.ctx.read_response(upload_id).unwrap().enabled());
    assert_eq!(
        click_id(&mut f, upload_id),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::UploadClipboardFile,
        }]
    );

    // A refusal/status notice from dispatch is surfaced directly on the Files view.
    f.hosts.list[0].native.work.as_mut().unwrap().status_notice =
        Some("Requires Clipboard write grant on the PC.".into());
    f.settle();
    assert!(shows(&f, "Requires Clipboard write grant on the PC."));
}

#[test]
fn clipboard_offers_require_the_controller_and_both_read_permissions_even_on_retry() {
    let mut work = sample_work_state();
    work.grants.files_write = true;
    work.grants.clipboard_write = true;
    for (id, state) in [
        (201, WorkFileOfferState::Pending),
        (202, WorkFileOfferState::Failed(String::new())),
    ] {
        work.file_offers.push(WorkFileOffer {
            offer_id: id,
            name: format!("example-{id}.pdf"),
            size_bytes: 4096,
            source_label: String::new(),
            accepted: false,
            state,
        });
    }
    let mut f = work_frames(Some(work.clone()));
    f.l.work_ui.select_tab(WorkTab::Files);
    for (controller, attached, clipboard, files) in [
        (false, true, true, true),
        (true, false, true, true),
        (true, true, false, true),
        (true, true, true, false),
        (true, true, true, true),
    ] {
        work.controller.as_mut().unwrap().is_self = controller;
        work.phase = if attached {
            WorkSessionPhase::Active
        } else {
            WorkSessionPhase::Detached
        };
        work.grants.clipboard_read = clipboard;
        work.grants.files_read = files;
        f.hosts.list[0].native.work = Some(work.clone());
        f.settle();
        let can_send = controller && attached;
        assert_eq!(
            f.ctx
                .read_response(Id::unique(FILES_CLIPBOARD_UPLOAD_ID))
                .unwrap()
                .enabled(),
            can_send
        );
        for id in [201u64, 202] {
            let accept = Id::unique(("work-files-accept-offer", id));
            let decline = Id::unique(("work-files-decline-offer", id));
            assert_eq!(
                f.ctx.read_response(accept).unwrap().enabled(),
                can_send && clipboard && files
            );
            assert!(f.ctx.read_response(decline).unwrap().enabled());
        }
    }
}

#[test]
fn h8_files_clipboard_offer_shows_negotiating_and_actionable_retry_on_failure() {
    let mut work = sample_work_state();
    work.file_offers = vec![
        WorkFileOffer {
            offer_id: 201,
            name: "in-flight.pdf".into(),
            size_bytes: 4096,
            source_label: String::new(),
            accepted: false,
            state: WorkFileOfferState::Negotiating,
        },
        WorkFileOffer {
            offer_id: 202,
            name: "rejected.pdf".into(),
            size_bytes: 8192,
            source_label: String::new(),
            accepted: false,
            state: WorkFileOfferState::Failed("Host rejected the file offer negotiation.".into()),
        },
    ];
    let mut f = work_frames(Some(work));
    let host = f.hosts.list[0].id;
    f.l.work_ui.select_tab(WorkTab::Files);
    f.settle();

    // Negotiating offer shows Negotiating badge and neither Accept nor Accepted.
    assert!(shows(&f, "Negotiating…"));
    assert!(
        f.ctx
            .read_response(Id::unique(("work-files-accept-offer", 201u64)))
            .is_none(),
        "offer in Negotiating state must not expose duplicate Accept button"
    );

    // Failed offer shows Negotiation failed badge + localized detail + actionable Retry & Decline!
    assert!(shows(&f, "Negotiation failed"));
    assert!(shows(&f, "Host rejected the file offer negotiation."));
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-accept-offer", 202u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::AcceptFileOffer { offer_id: 202 },
        }]
    );
    assert_eq!(
        click_id(&mut f, Id::unique(("work-files-decline-offer", 202u64))),
        vec![HostWorkIntent {
            host,
            attachment: None,
            intent: WorkIntent::DeclineFileOffer { offer_id: 202 },
        }]
    );
}

#[test]
#[ignore = "renders Wave 19C Desktop Work screenshots into NIGHTJAR_WORK_SHOTS"]
fn wave19c_desktop_work_screenshots() {
    use crate::config::Theme;
    use crate::strings::Lang;
    use std::path::PathBuf;

    let dir = std::env::var_os("NIGHTJAR_WORK_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/wave19c-desktop-work"));
    std::fs::create_dir_all(&dir).expect("create screenshot output dir");

    let load_ja_font = |ctx: &egui::Context| {
        if let Some(font_path) = std::env::var_os("NIGHTJAR_SHOTS_JA_FONT")
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .or_else(|| {
                [
                    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                    "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
                ]
                .into_iter()
                .map(PathBuf::from)
                .find(|p| p.exists())
            })
            && let Ok(bytes) = std::fs::read(&font_path)
        {
            let font = egui::FontData::from_owned(bytes);
            ctx.data_mut(|d| d.insert_temp(crate::theme::fonts_key(), Lang::Ja));
            ctx.set_fonts(crate::theme::definitions(crate::theme::SystemFonts {
                regular: Some(font.clone()),
                semibold: Some(font),
                ..Default::default()
            }));
        }
    };

    let make_frames = |theme: Theme, high_contrast: bool, lang: Lang, size: [f32; 2]| -> Frames {
        use crate::config::Language;
        let language = match lang {
            Lang::De => Language::German,
            Lang::Ja => Language::Japanese,
            _ => Language::English,
        };
        let look = crate::theme::Look::of(theme, false, high_contrast);
        crate::theme::own_look(look);
        crate::strings::set(lang);
        let mut f = home_with_games(1);
        f.l.settings.ui_zoom = 100;
        f.l.settings.theme = theme;
        f.l.settings.high_contrast = high_contrast;
        f.l.settings.language = language;
        crate::theme::set_theme_look(&f.ctx, look, true);
        if lang == Lang::Ja {
            load_ja_font(&f.ctx);
        } else {
            crate::theme::fonts_for(&f.ctx, lang);
        }
        f.size = size.into();
        f.native_ppp = 1.5;
        f.shots = true;
        let pc = &mut f.hosts.list[0];
        offer_work(pc, true);
        pc.record.last_home_work = true;
        pc.native.work = Some(rich_work_preview_state());
        f.settle();
        f
    };

    let shoot_tab = |theme: Theme, hc: bool, lang: Lang, tab: WorkTab, name: &str, height: f32| {
        let mut f = make_frames(theme, hc, lang, [1280.0, height]);
        f.l.work_ui.select_tab(tab);
        for _ in 0..8 {
            f.settle();
        }
        f.shoot(&dir, name);
    };

    let shoot_toolbar = |theme: Theme, hc: bool, lang: Lang, name: &str, with_dialog: bool| {
        let look = crate::theme::Look::of(theme, false, hc);
        crate::theme::own_look(look);
        crate::strings::set(lang);
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        crate::theme::set_theme_look(&ctx, look, true);
        if lang == Lang::Ja {
            load_ja_font(&ctx);
        } else {
            crate::theme::fonts_for(&ctx, lang);
        }
        let mut toolbar = WorkToolbar::default();
        toolbar.pinned = true;
        let work = rich_work_preview_state();
        let state = WorkToolbarState::from(&work);
        let size = vec2(1280.0, 520.0);
        let ppp = 1.5f32;
        let backdrop = if matches!(theme, Theme::Light) {
            egui::Color32::from_rgb(225, 229, 236)
        } else if matches!(theme, Theme::Oled) {
            egui::Color32::from_rgb(0, 0, 0)
        } else {
            egui::Color32::from_rgb(18, 21, 28)
        };
        let mut textures = egui::TexturesDelta::default();
        let mut shapes = Vec::new();
        let mut now = 0.0f64;

        let mut step_frame = |events: Vec<egui::Event>| {
            now += 0.1;
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(ppp);
            let output = ctx.run_ui(input, |ui| {
                ui.painter()
                    .rect_filled(Rect::from_min_size(Pos2::ZERO, size), 0.0, backdrop);
                let _ = toolbar.show(&ctx, &state);
            });
            textures.append(output.textures_delta);
            shapes = output.shapes;
        };

        for _ in 0..4 {
            step_frame(Vec::new());
        }
        if with_dialog {
            let pos = ctx
                .read_response(Id::unique(TOOLBAR_MODE_DESKTOP_ID))
                .expect("Desktop presentation button should be visible on toolbar")
                .rect
                .center();
            step_frame(vec![egui::Event::PointerMoved(pos)]);
            step_frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            step_frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]);
            for _ in 0..5 {
                step_frame(Vec::new());
            }
            assert!(
                toolbar.active_dialog().is_some(),
                "ConfirmDesktopSharing dialog should be open for screenshot"
            );
        }
        let primitives = ctx.tessellate(shapes, ppp);
        let mut canvas = crate::shot::Canvas::new((size.x * ppp) as usize, (size.y * ppp) as usize);
        canvas.update_textures(&textures);
        textures.clear();
        canvas.paint(&primitives, ppp);
        canvas.save(&dir.join(format!("{name}.png")));
    };

    // The masked invitation must fit the member card in all four looks and at handheld widths.
    for (theme, hc, lang, width, name) in [
        (Theme::Dark, false, Lang::En, 1280.0, "night-browser"),
        (Theme::Light, false, Lang::De, 960.0, "day-browser-de"),
        (Theme::Oled, false, Lang::Ja, 720.0, "oled-browser-ja"),
        (Theme::Dark, true, Lang::En, 720.0, "contrast-browser"),
    ] {
        let mut f = make_frames(theme, hc, lang, [width, 2200.0]);
        let pc = &mut f.hosts.list[0];
        pc.record.address = "studio.example".to_owned();
        pc.record.http_port = 47989;
        let tag = WorkAttachmentTag {
            host_id: pc.id,
            attachment_epoch: 1,
            generation: pc.native.work.as_ref().unwrap().generation,
        };
        f.l.work_ui.set_active_attachment(Some(tag));
        f.l.work_ui
            .set_browser_invite(Some(crate::ui::work::browser::Invite {
                attachment: tag,
                issued: Some((
                    std::sync::Arc::new(rubylight_native_api::workstation::BrowserGrant {
                        token: "mock-invite".into(),
                        expires_unix_ms: u64::MAX,
                    }),
                    std::time::Instant::now() + std::time::Duration::from_secs(3600),
                )),
                pending: false,
                notice: None,
            }));
        f.settle();
        assert!(click_id(&mut f, Id::unique("work-browser-panel")).is_empty());
        f.settle();
        assert!(shows(&f, "https://studio.example:47991/work/"));
        assert!(!shows(&f, "mock-invite"));
        f.shoot(&dir, name);
        let _ = click_id(&mut f, Id::unique("work-browser-panel"));
        let _ = click_id(&mut f, Id::unique("work-viewer-picker"));
        f.settle();
        assert!(shows(&f, "Office laptop"));
        assert!(!shows(&f, "preview-device-1"));
        f.shoot(&dir, &name.replace("browser", "viewers"));
    }

    // 1. All 6 Work tabs + toolbar + viewer-sharing confirmation dialog in Night theme (English).
    shoot_tab(
        Theme::Dark,
        false,
        Lang::En,
        WorkTab::Overview,
        "night-overview",
        1640.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::En,
        WorkTab::Applications,
        "night-applications",
        1360.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::En,
        WorkTab::Displays,
        "night-displays",
        1740.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::En,
        WorkTab::Devices,
        "night-devices",
        1920.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::En,
        WorkTab::Files,
        "night-files",
        1840.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::En,
        WorkTab::Performance,
        "night-performance",
        1620.0,
    );
    shoot_toolbar(Theme::Dark, false, Lang::En, "night-toolbar", false);
    shoot_toolbar(
        Theme::Dark,
        false,
        Lang::En,
        "night-confirm-desktop-sharing",
        true,
    );

    // 2. Day, OLED, High Contrast coverage across key tabs & toolbar.
    shoot_tab(
        Theme::Light,
        false,
        Lang::En,
        WorkTab::Overview,
        "day-overview",
        1640.0,
    );
    shoot_tab(
        Theme::Light,
        false,
        Lang::En,
        WorkTab::Files,
        "day-files",
        1840.0,
    );
    shoot_toolbar(Theme::Light, false, Lang::En, "day-toolbar", false);

    shoot_tab(
        Theme::Oled,
        false,
        Lang::En,
        WorkTab::Displays,
        "oled-displays",
        1740.0,
    );
    shoot_tab(
        Theme::Oled,
        false,
        Lang::En,
        WorkTab::Devices,
        "oled-devices",
        1920.0,
    );
    shoot_tab(
        Theme::Oled,
        false,
        Lang::En,
        WorkTab::Files,
        "oled-files",
        1840.0,
    );
    shoot_toolbar(Theme::Oled, false, Lang::En, "oled-toolbar", false);

    shoot_tab(
        Theme::Dark,
        true,
        Lang::En,
        WorkTab::Applications,
        "high-contrast-applications",
        1360.0,
    );
    shoot_tab(
        Theme::Dark,
        true,
        Lang::En,
        WorkTab::Files,
        "high-contrast-files",
        1840.0,
    );
    shoot_toolbar(Theme::Dark, true, Lang::En, "high-contrast-toolbar", false);

    // 3. German (de) and Japanese (ja) layout stress coverage + localized destructive dialogs (V1 + V3).
    shoot_tab(
        Theme::Dark,
        false,
        Lang::De,
        WorkTab::Overview,
        "de-overview",
        1640.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::De,
        WorkTab::Files,
        "de-files",
        1840.0,
    );
    shoot_toolbar(Theme::Dark, false, Lang::De, "de-toolbar", false);
    shoot_toolbar(
        Theme::Dark,
        false,
        Lang::De,
        "de-confirm-desktop-sharing",
        true,
    );

    shoot_tab(
        Theme::Dark,
        false,
        Lang::Ja,
        WorkTab::Overview,
        "ja-overview",
        1640.0,
    );
    shoot_tab(
        Theme::Dark,
        false,
        Lang::Ja,
        WorkTab::Files,
        "ja-files",
        1840.0,
    );
    shoot_toolbar(Theme::Dark, false, Lang::Ja, "ja-toolbar", false);
    shoot_toolbar(
        Theme::Dark,
        false,
        Lang::Ja,
        "ja-confirm-desktop-sharing",
        true,
    );

    // 4. Localized EndWorkstation destructive dialogs in de & ja.
    for (lang, name) in [
        (Lang::De, "de-end-workstation"),
        (Lang::Ja, "ja-end-workstation"),
    ] {
        let mut f = make_frames(Theme::Dark, false, lang, [1280.0, 800.0]);
        f.l.work_ui.dialog.open(WorkDialog::EndWorkstation {
            expected_generation: 42,
            expected_revision: 7,
            running_apps: vec!["Code Studio".into(), "Krita Studio".into()],
        });
        for _ in 0..8 {
            f.settle();
        }
        f.shoot(&dir, name);
    }

    // 5. Compact 1280x720 and 1280x800 viewport captures (V3).
    for (lang, tab, name, height) in [
        (
            Lang::En,
            WorkTab::Overview,
            "compact-1280x720-overview",
            720.0,
        ),
        (
            Lang::En,
            WorkTab::Displays,
            "compact-1280x720-displays",
            720.0,
        ),
        (Lang::En, WorkTab::Files, "compact-1280x720-files", 720.0),
        (
            Lang::De,
            WorkTab::Overview,
            "compact-1280x800-de-overview",
            800.0,
        ),
        (
            Lang::Ja,
            WorkTab::Overview,
            "compact-1280x800-ja-overview",
            800.0,
        ),
    ] {
        let mut f = make_frames(Theme::Dark, false, lang, [1280.0, height]);
        f.l.work_ui.select_tab(tab);
        for _ in 0..8 {
            f.settle();
        }
        f.shoot(&dir, name);
    }

    // Reset language back to English.
    crate::strings::set(Lang::En);
}
