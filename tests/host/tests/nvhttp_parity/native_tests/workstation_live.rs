//! Test-only child and worker. No sign-in, application launch, system input,
//! audio hardware or graphics device is required by these loopback checks.
use super::*;
use butterpollo_stream::workstation::services::{self, BrowserPeers, BrowserSession};
use butterpollo_stream::workstation::{
    WorkstationRuntime,
    recovery::{Mutation, Outcome, Recovery},
    worker::{self, Action, Inventory},
};
use butterpollo_webrtc::workstation::Peers;
use host::{
    child::{ChildDesktop, ChildSessions},
    provider::{ProviderFrame, ProviderSession},
};
use std::{
    net::TcpListener,
    sync::atomic::{AtomicU64, Ordering},
};

const GUEST_WS_HEADERS: &str =
    "Origin: https://localhost\r\nSec-WebSocket-Protocol: rubylight.work.v1\r\n";

#[path = "workstation_live/native_viewer.rs"]
mod native_viewer;

fn evidence(n: u64) -> host::IsolationEvidence {
    host::IsolationEvidence {
        sample: n,
        session: host::SessionEvidence {
            target: host::SessionIdentity {
                provider: "test".into(),
                session_id: 2,
                account: "account".into(),
                logon_id: 7,
                desktop: "default".into(),
                worker_pid: 11,
                worker_created: 12,
            },
            console_session_id: 1,
            console_account: "account".into(),
            target_active: true,
            console_active: true,
        },
        media: host::MediaBoundary {
            display_lease: 1,
            audio_lease: 2,
            display_bound: true,
            audio_bound: true,
        },
        input: host::InputBoundary {
            desktop_lease: 3,
            targets_worker: true,
            console_isolated: true,
            supported: true,
        },
        clipboard: host::ClipboardBoundary {
            clipboard_lease: 4,
            isolated: true,
        },
        device: host::DeviceBoundary {
            device_lease: 5,
            isolated: true,
        },
    }
}
struct Desktop;
impl ChildDesktop for Desktop {
    fn connect(&mut self, _: u64) -> worker::Result<ChildSessions> {
        Ok(ChildSessions {
            parent: 1,
            child: 2,
        })
    }
    fn recheck(&mut self, g: u64) -> worker::Result<ChildSessions> {
        self.connect(g)
    }
    fn pinned_worker(&self, _: u64) -> worker::Result<Option<host::SessionEvidence>> {
        Ok(Some(evidence(1).session))
    }
    fn end(&mut self, _: u64) -> worker::Result<()> {
        Ok(())
    }
}
struct Stub {
    next: AtomicU64,
    fail_release: std::sync::atomic::AtomicBool,
    fail_inventory: std::sync::atomic::AtomicBool,
    fail_observe: std::sync::atomic::AtomicBool,
    peers: Peers,
    desktop_enabled: bool,
    allow_browser_control: bool,
    fail_next_prepare: Arc<std::sync::atomic::AtomicBool>,
    scope: std::sync::Mutex<String>,
    admitted: std::sync::Mutex<Vec<(u64, u64, host::Role)>>,
    decision: std::sync::Mutex<Option<(host::Attachment, u64)>>,
    videos: Vec<Arc<native_viewer::SyntheticVideo>>,
    browser_viewer: std::sync::Mutex<Option<(host::Attachment, host::Attachment)>>,
}
impl Stub {
    fn new(
        desktop_enabled: bool,
        allow_browser_control: bool,
        fail_next_prepare: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            next: AtomicU64::new(2),
            fail_release: Default::default(),
            fail_inventory: Default::default(),
            fail_observe: Default::default(),
            peers: Peers::new("127.0.0.1".parse().unwrap()),
            desktop_enabled,
            allow_browser_control,
            fail_next_prepare,
            scope: std::sync::Mutex::new("apps".into()),
            admitted: Default::default(),
            decision: Default::default(),
            videos: Vec::new(),
            browser_viewer: Default::default(),
        }
    }
}
impl Recovery for Stub {
    fn restore_if_owned(&self, _: &Mutation) -> anyhow::Result<Outcome> {
        Ok(Outcome::AlreadyReleased)
    }
}
impl worker::Services for Stub {
    fn interrupt(&self) {}
    fn approve_browser(&self, owner: &host::Attachment, visit: u64) -> bool {
        if !self.allow_browser_control {
            return false;
        }
        let mut slot = self.decision.lock().unwrap();
        if slot.is_some() {
            return false;
        }
        *slot = Some((owner.clone(), visit));
        true
    }
    fn rebind_browser_control(
        &self,
        old: &host::Attachment,
        new: &host::Attachment,
        visit: u64,
    ) -> bool {
        if !self.allow_browser_control
            || old.id == new.id
            || new.role != host::Role::Control
            || new.device != old.device
            || new.path != old.path
            || new.presentation != old.presentation
            || new.generation < old.generation
        {
            return false;
        }
        let mut slot = self.decision.lock().unwrap();
        let Some((owner, id)) = slot.as_mut() else {
            return false;
        };
        if *owner != *old || *id != visit {
            return false;
        }
        *owner = new.clone();
        true
    }
    fn browser_control(&self, owner: &host::Attachment, visit: u64) -> bool {
        self.allow_browser_control
            && self
                .decision
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(current, id)| current == owner && *id == visit)
    }
    fn controller_admitted(&self, session: &ProviderSession, member: &host::Attachment) {
        self.admitted
            .lock()
            .unwrap()
            .push((session.generation, member.generation, member.role));
    }
    fn capabilities(&self) -> wire::WorkstationCapabilities {
        wire::WorkstationCapabilities {
            pen_input: true,
            desktop_presentation: self.desktop_enabled,
            ..Default::default()
        }
    }
    fn presentation(&self) -> String {
        self.scope.lock().unwrap().clone()
    }
    fn prepare_presentation(
        &self,
        _member: &host::Attachment,
        scope: &str,
    ) -> worker::Result<worker::PreparedPresentation> {
        if self.fail_next_prepare.swap(false, Ordering::AcqRel) {
            return Err(host::provider::ProviderError::Unavailable);
        }
        if scope == "desktop" && !self.desktop_enabled {
            return Err(host::provider::ProviderError::Unavailable);
        }
        Ok(worker::PreparedPresentation {
            scope: scope.into(),
            selected_id: if scope == "desktop" { 1 } else { 0 },
            browser_app: 0,
            surface_size: None,
        })
    }
    fn commit_presentation(&self, prepared: worker::PreparedPresentation) {
        *self.scope.lock().unwrap() = prepared.scope;
    }
    fn signal(
        self: Arc<Self>,
        member: &host::Attachment,
        visit: u64,
        control: bool,
        current: Arc<dyn Fn() -> bool + Send + Sync>,
        message: &Value,
        _activity: Arc<dyn Fn() + Send + Sync>,
    ) -> worker::Result<Option<Value>> {
        if !self.allow_browser_control {
            assert!(!control);
        }
        let session = BrowserSession {
            access: None,
            member: member.clone(),
            control,
            surface: Arc::new(std::sync::RwLock::new(
                butterpollo_stream::workstation::services::BrowserSurface {
                    revision: 1,
                    size: (640, 480),
                },
            )),
            current,
            input: Arc::new(|_, _| panic!("viewer routed input")),
            connected: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            release: Arc::new(|| {}),
        };
        let response = self.peers.signal(visit, session.clone(), message).unwrap();
        if message["type"] == "work-attach" {
            assert!(self.peers.pending(member));
            assert!(self.peers.signal(visit, session, message).is_err());
        }
        Ok(response)
    }
    fn close_browser(&self, visit: u64) {
        self.peers.close(visit);
        let mut slot = self.decision.lock().unwrap();
        if slot.as_ref().is_some_and(|(_, id)| *id == visit) {
            *slot = None;
        }
    }
    fn browser_viewer_attach(&self, issuer: &host::Attachment, member: &host::Attachment) {
        *self.browser_viewer.lock().unwrap() = Some((issuer.clone(), member.clone()));
    }

    fn browser_viewer_detach(&self, member: &host::Attachment) {
        self.browser_viewer
            .lock()
            .unwrap()
            .take_if(|(_, held)| held == member);
    }

    fn browser_viewer_member(&self, issuer: &host::Attachment) -> Option<host::Attachment> {
        self.browser_viewer
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(original, _)| original == issuer)
            .map(|(_, viewer)| viewer.clone())
    }

    fn browser_video_app(&self) -> Option<u64> {
        self.videos.last().map(|video| video.app_id())
    }

    fn browser_video(
        &self,
        member: &host::Attachment,
        app: u64,
        unit: &host::presentation::bridge::AccessUnit,
    ) -> bool {
        assert_eq!(self.browser_video_app(), Some(app));
        let current = self.browser_viewer.lock().unwrap();
        let recipient = if member.role == host::Role::Viewer {
            let Some((origin, viewer)) = current.as_ref() else {
                return false;
            };
            if member != viewer {
                return false;
            }
            origin
        } else {
            member
        };
        self.peers.video(recipient, unit)
    }
    fn browser_pending(&self, member: &host::Attachment) -> bool {
        self.peers.pending(member)
    }
    fn browser_pending_visits(&self, member: &host::Attachment) -> Vec<u64> {
        self.peers.pending_visits(member)
    }
    fn browser_alive(&self, visit: u64) -> bool {
        self.peers.alive(visit)
    }
    fn approved(&self) -> Option<host::catalog::Approved> {
        let mut approved = host::catalog::Approved::new();
        for video in &self.videos {
            approved.insert(video.app_id(), Default::default());
        }
        Some(approved)
    }
    fn windows(
        &self,
        _publisher: &host::Attachment,
        _member: &host::Attachment,
    ) -> worker::Result<Vec<host::supervisor::Application>> {
        Ok(self
            .videos
            .iter()
            .map(|video| host::supervisor::Application {
                id: video.app_id(),
                reopen: None,
            })
            .collect())
    }
    fn emit(
        &self,
        member: &host::Attachment,
        track: (u64, u64),
        packets: &[Vec<u8>],
        send: &mut dyn FnMut(&[u8]) -> bool,
    ) -> bool {
        !self.videos.is_empty()
            && !packets.is_empty()
            && packets.iter().all(|packet| {
                rubylight_wire::work_bind::video_record(member.generation, track, packet)
                    .is_ok_and(|record| send(&record))
            })
    }
    fn test_window(
        &self,
        app_id: u64,
    ) -> Option<
        Box<
            dyn butterpollo_session::workstation::presentation::feed::WindowSource<
                    Image = (),
                    Encoded = butterpollo_session::workstation::presentation::bridge::AccessUnit,
                > + Send,
        >,
    > {
        self.videos
            .iter()
            .find(|video| video.app_id() == app_id)
            .map(|video| video.source())
    }
    fn observe(&self, _: &ProviderSession) -> worker::Result<host::IsolationEvidence> {
        if self.fail_observe.load(Ordering::Acquire) {
            return Err(host::provider::ProviderError::Unavailable);
        }
        Ok(evidence(self.next.fetch_add(1, Ordering::Relaxed)))
    }
    fn first_frame(
        &self,
        s: &ProviderSession,
        presentation: host::PresentationId,
    ) -> worker::Result<ProviderFrame> {
        Ok(ProviderFrame {
            identity: s.identity.clone(),
            presentation,
            sequence: self.next.fetch_add(1, Ordering::Relaxed),
        })
    }
    fn effects(&self, _: u64, effects: host::Effects) -> worker::Result<()> {
        if effects.close_channels && self.fail_release.load(Ordering::Acquire) {
            return Err(host::provider::ProviderError::Unavailable);
        }
        Ok(())
    }
    fn shutdown(&self, _: u64) -> worker::Result<()> {
        Ok(())
    }
    fn inventory(&self, _: &ProviderSession) -> worker::Result<Inventory> {
        if self.fail_inventory.load(Ordering::Acquire) {
            return Err(host::provider::ProviderError::Unavailable);
        }
        Ok(Inventory {
            processes: vec![wire::ProcessSummary {
                pid: 42,
                created_unix_ms: 123,
                kind: wire::ProcessKind::App,
            }],
            ..Default::default()
        })
    }
    fn plan(&self, _: u64, _: &Action) -> worker::Result<Vec<Mutation>> {
        Ok(vec![])
    }
    fn execute(
        &self,
        _: &ProviderSession,
        a: &Action,
        allowed: &dyn Fn() -> bool,
    ) -> worker::Result<()> {
        assert!(allowed());
        assert!(matches!(
            a,
            Action::Manage(wire::ManageOperation::TerminateProcess {
                pid: 42,
                created_unix_ms: 123
            })
        ));
        Ok(())
    }
}
pub(super) fn register(s: &Setup) {
    let _ = register_stub_with(s, false, false);
}
fn register_stub_with(
    s: &Setup,
    desktop_enabled: bool,
    allow_browser_control: bool,
) -> Arc<std::sync::atomic::AtomicBool> {
    register_stub_with_tracked(s, desktop_enabled, allow_browser_control).0
}
fn register_stub_with_tracked(
    s: &Setup,
    desktop_enabled: bool,
    allow_browser_control: bool,
) -> (Arc<std::sync::atomic::AtomicBool>, Arc<Stub>) {
    let fail_next_prepare = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let services = Arc::new(Stub::new(
        desktop_enabled,
        allow_browser_control,
        fail_next_prepare.clone(),
    ));
    let mut bad = evidence(1);
    bad.input.console_isolated = false;
    let bind = || TcpListener::bind("127.0.0.1:0").unwrap();
    assert!(
        WorkstationRuntime::register_test(s.host(), &bad, services.clone(), bind(), Desktop)
            .is_err()
    );
    assert!(s.host().work_runtime.get().is_none() && s.host().workspaces.get().is_none());
    WorkstationRuntime::register_test(s.host(), &evidence(1), services.clone(), bind(), Desktop)
        .unwrap();
    (fail_next_prepare, services)
}
async fn start(s: &Setup) -> wire::AttachmentTicket {
    grant_work(s, true, false, false);
    start_granted(s).await
}
async fn start_granted(s: &Setup) -> wire::AttachmentTicket {
    let req = session_body("", 1, 0, 0, json!({"action":"start"}));
    let reply = post_json(s, &s.connection, wire::SESSION_PATH, req.clone()).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["result"], "ticket");
    assert_eq!(
        post_json(s, &s.connection, wire::SESSION_PATH, req)
            .await
            .json(),
        reply.json()
    );
    serde_json::from_value(reply.json()["ticket"].clone()).unwrap()
}
fn request(ticket: &wire::AttachmentTicket, id: u64, operation: Value) -> Value {
    json!({"request_id":id,"attachment":ticket.attachment_token,"generation":ticket.generation,"operation":operation})
}
fn grant_owner_control(s: &Setup) {
    let clients = std::slice::from_ref(&s.client);
    let snap = s.host().work_access.snapshot(clients).unwrap();
    s.host()
        .work_access
        .update(
            clients,
            host::access::Update::Grant {
                id: snap.devices[0].id.clone(),
                expected_revision: snap.revision,
                grant: host::access::Grant {
                    view: true,
                    control: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
}
fn grant_device(s: &Setup, name: &str, grant: host::access::Grant) -> String {
    let roster = s.host().paired.read().unwrap();
    let snapshot = s.host().work_access.snapshot(&roster.clients).unwrap();
    let id = snapshot
        .devices
        .iter()
        .find(|d| d.name == name)
        .unwrap()
        .id
        .clone();
    s.host()
        .work_access
        .update(
            &roster.clients,
            host::access::Update::Grant {
                expected_revision: snapshot.revision,
                id: id.clone(),
                grant,
            },
        )
        .unwrap();
    id
}
async fn start_ticket(s: &Setup) -> wire::AttachmentTicket {
    let reply = post_json(
        s,
        &s.connection,
        wire::SESSION_PATH,
        session_body("", 1, 0, 0, json!({"action":"start"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    serde_json::from_value(reply.json()["ticket"].clone()).unwrap()
}
async fn status_json(s: &Setup, conn: &Connection) -> Value {
    call(s, conn, "GET", wire::STATUS_PATH, b"").await.json()
}
async fn status_revision(s: &Setup, conn: &Connection) -> u64 {
    status_json(s, conn).await["revision"].as_u64().unwrap()
}
async fn disconnect_owner(
    s: &Setup,
    owner: &wire::AttachmentTicket,
    request_id: u64,
    expected_revision: u64,
) -> Reply {
    let reply = post_json(
        s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            request_id,
            owner.generation,
            expected_revision,
            json!({"action":"disconnect"}),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply
}
async fn issue_browser_code(s: &Setup, ticket: &wire::AttachmentTicket, id: u64) -> Value {
    post_json(
        s,
        &s.connection,
        wire::BROWSER_PATH,
        request(ticket, id, json!({"op":"issue","seconds":60})),
    )
    .await
    .json()["issued"]["token"]
        .clone()
}
async fn exchange_browser(s: &Setup, code: &Value, device_name: &str, role: &str) -> Reply {
    web(
        s,
        "/work/auth",
        Some(json!({"code":code,"device_name":device_name,"requested_role":role})),
        None,
    )
    .await
}
async fn exchange_browser_ok(s: &Setup, code: &Value, device_name: &str, role: &str) -> Value {
    let reply = exchange_browser(s, code, device_name, role).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply.json()
}
async fn spawn_guest_ws_server(s: &Setup) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router =
        butterpollo_web::web::guest_router(s.host().clone()).layer(Extension(s.connection.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, server)
}
async fn wait_setup_idle(s: &Setup) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while services::setup_state(s.host()).0 == "checking" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn paired_tls_binds_microphone_refusal_and_detaches_on_close() {
    let s = Setup::with(VIEW_BIT);
    let ticket = start(&s).await;
    assert_eq!(ticket.work_alpn, wire::WORK_ALPN);
    assert!(
        ticket
            .resume_binding
            .as_ref()
            .is_some_and(|s| s.len() == 32)
    );
    butterpollo_stream::workstation::listener::loopback_test(s.host(), &ticket).unwrap();
    let after = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = status_json(&s, &s.connection).await;
            if status["phase"] == "detached" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let req = session_body(
        "",
        2,
        after["generation"].as_u64().unwrap(),
        after["revision"].as_u64().unwrap(),
        json!({"action":"resume"}),
    );
    let resumed = post_json(&s, &s.connection, wire::SESSION_PATH, req)
        .await
        .json();
    assert_eq!(resumed["result"], "ticket");
    assert_eq!(resumed["ticket"]["generation"], ticket.generation + 1);
    assert!(resumed["ticket"]["resume_binding"].as_str() == ticket.resume_binding.as_deref());
    assert_ne!(
        resumed["ticket"]["attachment_token"],
        ticket.attachment_token
    );
    post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&ticket, 3, json!({"op":"list"})),
    )
    .await
    .assert_error(409, "not_session_owner");
}
#[tokio::test]
async fn live_operations_require_the_exact_ticket_pid_and_creation_time() {
    let s = Setup::with(VIEW_BIT);
    let t = start(&s).await;
    for (id, path, op) in [
        (2, wire::APPS_PATH, "list"),
        (3, wire::DISPLAYS_PATH, "get"),
        (4, wire::VIEWERS_PATH, "list"),
        (5, wire::MANAGE_PATH, "list_processes"),
    ] {
        let r = post_json(&s, &s.connection, path, request(&t, id, json!({"op":op}))).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["generation"], t.generation);
    }
    for (id, stamp, expected) in [(6, 122, false), (7, 123, true)] {
        let r = post_json(
            &s,
            &s.connection,
            wire::MANAGE_PATH,
            request(
                &t,
                id,
                json!({"op":"terminate_process","pid":42,"created_unix_ms":stamp}),
            ),
        )
        .await;
        assert_eq!(r.status == StatusCode::OK, expected, "{}", r.text());
    }
}

async fn web(
    s: &Setup,
    path: &str,
    body: Option<Value>,
    login: Option<&(String, String)>,
) -> Reply {
    use butterpollo_web::web::{guest_router, router};
    let router = if path.starts_with("/work/") {
        guest_router(s.host().clone())
    } else {
        router(s.host().clone())
    };
    let mut request = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .header("host", "localhost")
        .header("origin", "https://localhost")
        .header("content-type", "application/json");
    if let Some((cookie, csrf)) = login {
        request = request
            .header("cookie", cookie)
            .header("x-csrf-token", csrf);
    }
    let result = router
        .layer(Extension(s.connection.clone()))
        .oneshot(
            request
                .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = result.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: to_bytes(body, 1 << 20).await.unwrap().to_vec(),
    }
}
fn login(s: &Setup) -> (String, String) {
    use butterpollo_session::state::Credentials;
    s.host()
        .save_credentials(&Credentials::new("admin".into(), "test-work").unwrap())
        .unwrap();
    let (cookie, _, csrf, _) = s
        .host()
        .new_web_session(
            "admin".into(),
            false,
            "test".into(),
            "127.0.0.1".into(),
            None,
        )
        .unwrap();
    (format!("__Host-apollo_session={cookie}"), csrf)
}

/// Resolve Windows 8.3 short names in `%TEMP%` (e.g. `C:\Users\RUNNER~1\...`
/// on GitHub Actions `windows-2022`) so `pin_directories` / `policy_exists`
/// matches `GetFinalPathNameByHandleW`.
fn canonical_profile() -> std::path::PathBuf {
    let raw = Fixture::profile();
    let canonical = raw.canonicalize().unwrap_or(raw);
    let text = canonical.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => std::path::PathBuf::from(format!(r"\\{rest}")),
        None => std::path::PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text)),
    }
}

fn canonical_setup(perm: u32) -> Setup {
    let f = Fixture::load(canonical_profile());
    let client = f.client(perm);
    let connection = f.connection(true);
    Setup {
        f,
        client,
        connection,
    }
}

#[tokio::test]
async fn console_setup_has_a_stable_contract_before_and_after_registration() {
    let s = canonical_setup(VIEW_BIT);
    let auth = login(&s);
    for registered in [false, true] {
        if registered {
            register(&s);
        }
        let status = web(&s, "/api/workstations", None, Some(&auth)).await.json();
        assert_eq!(status["host_base_port"], 47989);
        assert_eq!(status["reserved_ports"], json!([3389]));
        assert_eq!(
            status["setup_state"],
            if registered { "ready" } else { "unconfigured" }
        );
        assert_eq!(
            status["provisioning"],
            json!({
                "enabled":false, "port":55421, "playback":false, "microphone":false,
                "presentation_default":"apps", "applications":[], "shared_folders":[]
            })
        );
        for key in [
            "wheel_input",
            "pen_input",
            "security_key",
            "clipboard_image",
            "files_download",
            "multi_app",
            "microphone",
            "desktop_presentation",
        ] {
            assert!(status["capabilities"][key].is_boolean(), "{key}");
        }
        assert_eq!(status["capabilities"]["pen_input"], registered);
        let checks = status["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 9);
        let mut count = 0;
        for repair in checks.iter().filter_map(|row| row.get("repair")) {
            for field in ["id", "label", "summary"] {
                assert!(!repair[field].as_str().unwrap().is_empty());
            }
            for field in [
                "requires_elevation",
                "requires_restart",
                "requires_sign_out",
                "automated",
            ] {
                assert!(repair[field].is_boolean());
            }
            count += 1;
        }
        assert!(count > 0);
        let post = |body| web(&s, "/api/workstations", Some(body), Some(&auth));
        for id in [
            "verify_rdp_listener",
            "configure_virtual_audio",
            "configure_applications",
        ] {
            let guidance = post(json!({"action":"repair","repair_id":id})).await;
            assert_eq!(guidance.status, StatusCode::OK);
            assert_eq!(guidance.json()["repair"]["id"], id);
            assert_eq!(guidance.json()["repair"]["automated"], false);
        }
        assert_eq!(
            post(json!({"action":"repair","repair_id":"unrecognized"}))
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
        assert!(
            post(json!({"action":"save_setup","provisioning":{"enabled":true,"port":0}}))
                .await
                .status
                .is_client_error()
        );
    }
}

#[tokio::test]
async fn setup_reports_effective_host_port_and_rejects_all_advertised_reservations() {
    use butterpollo_stream::state::Host;
    let directory = canonical_profile();
    let f = Fixture {
        host: Host::load(directory.clone(), directory.join("assets"), Some(51234)).unwrap(),
    };
    let s = Setup {
        client: f.client(VIEW_BIT),
        connection: f.connection(true),
        f,
    };
    let auth = login(&s);
    {
        let mut config = s.host().config.write().unwrap();
        for (key, value) in [
            ("port", "50123"),
            ("enable_dsu_server", "true"),
            ("dsu_server_port", "31234"),
            ("webrtc_server", "true"),
            ("webrtc_port", "31235"),
            ("webrtc_media_port", "31236"),
        ] {
            config.values.insert(key.into(), value.into());
        }
    }
    let bind = "127.0.0.1".parse().unwrap();
    services::start(s.host(), bind, Arc::new(Peers::new(bind)));
    wait_setup_idle(&s).await;
    let snapshot = web(&s, "/api/workstations", None, Some(&auth)).await.json();
    assert_eq!(snapshot["host_base_port"], 51234);
    assert_eq!(
        snapshot["reserved_ports"],
        json!([3389, 31234, 31235, 31236])
    );
    for port in [51229, 51255, 3389, 31234, 31235, 31236] {
        let response = web(
            &s,
            "/api/workstations",
            Some(json!({
                "action":"save_setup","provisioning":{"enabled":true,"port":port}
            })),
            Some(&auth),
        )
        .await;
        assert_eq!(response.status, StatusCode::BAD_REQUEST);
        assert!(response.text().contains("overlaps"), "{}", response.text());
    }
}

#[tokio::test]
async fn stale_concurrent_setup_saves_leave_persisted_policy_intact() {
    use butterpollo_session::workstation::setup;
    let s = canonical_setup(VIEW_BIT);
    let auth = login(&s);
    let directory = &s.host().directory;
    let saved = setup::WorkstationProvisioning {
        port: 55435,
        ..Default::default()
    };
    setup::save_provisioning(directory, &saved).unwrap();
    // Only the disposable test profile is involved. No child is provisioned.
    if butterpollo_win_io::process::elevated().unwrap() {
        butterpollo_win_io::process::restrict_to_administrators(directory).unwrap();
    }
    let bind = "127.0.0.1".parse().unwrap();
    services::start(s.host(), bind, Arc::new(Peers::new(bind)));
    wait_setup_idle(&s).await;
    let get = || web(&s, "/api/workstations", None, Some(&auth));
    let post = |body| web(&s, "/api/workstations", Some(body), Some(&auth));
    let snapshot = get().await.json();
    let revision = snapshot["provisioning_revision"].as_u64().unwrap();
    let stale = json!({"action":"save_setup","expected_revision":revision+1,
        "provisioning":{"enabled":false,"port":55422}});
    let (a, b) = tokio::join!(post(stale.clone()), post(stale));
    for response in [a, b] {
        assert_eq!(response.status, StatusCode::CONFLICT);
        assert!(response.text().contains("Refresh Setup"));
    }
    let after = get().await.json();
    assert_eq!(after["provisioning"], snapshot["provisioning"]);
    assert_eq!(after["provisioning_revision"], revision);
    assert_eq!(setup::load_provisioning(directory).unwrap(), Some(saved));
    if butterpollo_win_io::process::elevated().unwrap() {
        assert_eq!(snapshot["provisioning"]["port"], 55435);
        let change = |port| {
            json!({"action":"save_setup","expected_revision":revision,
            "provisioning":{"enabled":false,"port":port}})
        };
        let (a, b) = tokio::join!(post(change(55436)), post(change(55437)));
        let winner = match (a.status, b.status) {
            (StatusCode::OK, StatusCode::CONFLICT) => 55436,
            (StatusCode::CONFLICT, StatusCode::OK) => 55437,
            _ => panic!("unexpected setup results {} / {}", a.text(), b.text()),
        };
        wait_setup_idle(&s).await;
        assert_eq!(post(change(55438)).await.status, StatusCode::CONFLICT);
        assert_eq!(get().await.json()["provisioning_revision"], revision + 1);
        assert_eq!(
            setup::load_provisioning(directory).unwrap().unwrap().port,
            winner
        );
    }
}

#[tokio::test]
async fn console_reverification_retires_only_an_idle_registration_and_can_reinstall() {
    use butterpollo_stream::workstation::runtime::Management;
    let s = canonical_setup(VIEW_BIT);
    let auth = login(&s);
    let bind = "127.0.0.1".parse().unwrap();
    services::start(s.host(), bind, Arc::new(Peers::new(bind)));
    // No policy in this disposable host. No Windows child or real account.
    wait_setup_idle(&s).await;
    assert_eq!(services::setup_state(s.host()).0, "unconfigured");
    let post = |body| web(&s, "/api/workstations", Some(body), Some(&auth));
    let collision =
        post(json!({"action":"save_setup","provisioning":{"enabled":true,"port":3389}})).await;
    assert_eq!(collision.status, StatusCode::BAD_REQUEST);
    assert!(collision.text().contains("overlaps"));
    register(&s);
    let old = s.host().work_runtime.get().unwrap();
    // An idle listener may be finishing its maintenance tick.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let response = post(json!({"action":"repair","repair_id":"revalidate_policy"})).await;
            if response.status == StatusCode::OK {
                break;
            }
            assert_eq!(response.status, StatusCode::BAD_REQUEST);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    wait_setup_idle(&s).await;
    assert!(s.host().work_runtime.get().is_none() && s.host().workspaces.get().is_none());
    register(&s);
    assert!(old.management(s.host(), Management::Status).is_err());
    let current = s.host().work_runtime.get().unwrap();
    assert!(!Arc::ptr_eq(&old, &current));
    assert!(current.management(s.host(), Management::Status).is_ok());
}

#[tokio::test]
async fn console_security_key_requires_control_and_cannot_enable_an_unverified_bridge() {
    let s = Setup::with(VIEW_BIT);
    let auth = login(&s);
    grant_work(&s, true, false, false);
    let get = || web(&s, "/api/workstations", None, Some(&auth));
    let before = get().await.json();
    let device = &before["access"]["devices"][0];
    assert_eq!(device["grant"]["security_key"], false);
    let set = |control: bool| {
        let mut grant = device["grant"].clone();
        grant["control"] = json!(control);
        grant["security_key"] = json!(true);
        web(
            &s,
            "/api/workstations",
            Some(json!({
                "op":"grant", "expected_revision":before["access"]["revision"],
                "id":device["id"], "grant":grant
            })),
            Some(&auth),
        )
    };
    assert_eq!(set(false).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(set(true).await.status, StatusCode::OK);
    let after = get().await.json();
    assert_eq!(after["access"]["devices"][0]["grant"]["security_key"], true);
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    let status: wire::Status = serde_json::from_value(status).unwrap();
    assert!(status.caller.has_security_key());
    assert!(!status.capabilities.security_key);
}

fn managed_controller() -> (Setup, Arc<Stub>) {
    let s = Setup::with(VIEW_BIT);
    let (_, stub) = register_stub_with_tracked(&s, true, true);
    grant_owner_control(&s);
    (s, stub)
}

#[tokio::test]
async fn console_status_keeps_repair_reachable_if_the_worker_dies_during_inventory() {
    let (s, stub) = managed_controller();
    let auth = login(&s);
    let get = || web(&s, "/api/workstations", None, Some(&auth));
    start_granted(&s).await;
    stub.fail_inventory.store(true, Ordering::Release);
    assert_eq!(get().await.status, StatusCode::SERVICE_UNAVAILABLE);
    stub.fail_inventory.store(false, Ordering::Release);
    let active = get().await.json();
    assert_eq!(active["session"]["phase"], "active");
    assert_eq!(active["processes"][0]["pid"], 42);
    stub.fail_release.store(true, Ordering::Release);
    stub.fail_inventory.store(true, Ordering::Release);
    stub.fail_observe.store(true, Ordering::Release);
    let reply = get().await;
    assert_eq!(reply.status, StatusCode::OK);
    let blocked = reply.json();
    assert_eq!(blocked["session"]["phase"], "blocked");
    assert!(blocked["session"]["controller"].is_null());
    assert_eq!(blocked["processes"], json!([]));
    assert_eq!(blocked["repair"]["id"], "retry_cleanup");
    assert!(blocked["access"]["revision"].is_u64());
    stub.fail_release.store(false, Ordering::Release);
    let end = web(
        &s,
        "/api/workstations",
        Some(json!({
            "op":"end_session", "expected_revision":blocked["access"]["revision"],
            "generation":blocked["session"]["generation"]
        })),
        Some(&auth),
    )
    .await;
    assert_eq!(end.status, StatusCode::OK);
    assert_eq!(get().await.json()["session"]["phase"], "idle");
}

#[tokio::test]
async fn console_end_retries_only_the_matching_generation_and_requires_cleanup_proof() {
    let (s, stub) = managed_controller();
    let auth = login(&s);
    let get = || web(&s, "/api/workstations", None, Some(&auth));
    let command = |op: &str, state: &Value, generation: u64| {
        web(
            &s,
            "/api/workstations",
            Some(json!({
                "op":op, "expected_revision":state["access"]["revision"], "generation":generation
            })),
            Some(&auth),
        )
    };
    let owner = start_granted(&s).await;
    stub.fail_release.store(true, Ordering::Release);
    let state = get().await.json();
    assert!(
        !command("disconnect_controller", &state, owner.generation)
            .await
            .status
            .is_success()
    );
    let blocked = get().await.json();
    assert_eq!(blocked["repair"]["id"], "retry_cleanup");
    let generation = blocked["session"]["generation"].as_u64().unwrap();
    assert!(
        !command("end_session", &blocked, generation)
            .await
            .status
            .is_success()
    );
    let pending = get().await.json();
    assert_eq!(pending["session"]["phase"], "blocked");
    stub.fail_release.store(false, Ordering::Release);
    assert_eq!(
        command("end_session", &pending, generation + 1)
            .await
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        command("end_session", &pending, generation).await.status,
        StatusCode::OK
    );
    let ended = get().await.json();
    assert_eq!(ended["session"]["phase"], "idle");
    assert!(ended["repair"].is_null());
}

#[tokio::test]
async fn console_management_checks_revision_and_generation() {
    let s = Setup::with(VIEW_BIT);
    let auth = login(&s);
    let get = || web(&s, "/api/workstations", None, Some(&auth));
    let post = |body| web(&s, "/api/workstations", Some(body), Some(&auth));
    assert_eq!(get().await.json()["enabled"], false);
    let t = start(&s).await;
    let status = get().await.json();
    assert_eq!(status["enabled"], true);
    assert_eq!(status["session"]["generation"], t.generation);
    assert_eq!(status["processes"][0]["start_time_ms"], 123);
    let rev = status["access"]["revision"].as_u64().unwrap();
    let prefs = json!({"op":"profile","expected_revision":rev,"profile":"custom","custom_profile":{"max_fps":45,"bandwidth_mbps":18}});
    assert_eq!(post(prefs.clone()).await.json()["profile"], "custom");
    assert_eq!(post(prefs).await.status, StatusCode::CONFLICT);
    let idle = json!({"op":"idle_policy","expected_revision":rev+1,"idle_policy":{"mode":"auto_detach","timeout_minutes":10,"disconnect_on_lock":true}});
    assert_eq!(
        post(idle).await.json()["idle_policy"]["timeout_minutes"],
        10
    );
    let disconnect = |generation| json!({"op":"disconnect_controller","expected_revision":rev+2,"generation":generation});
    assert_eq!(
        post(disconnect(t.generation + 1)).await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(post(disconnect(t.generation)).await.status, StatusCode::OK);
    let detached = get().await.json();
    assert_eq!(detached["session"]["phase"], "detached");
    assert_eq!(post(json!({"op":"end_session","expected_revision":rev+3,"generation":detached["session"]["generation"]})).await.status,StatusCode::OK);
    assert_eq!(get().await.json()["session"]["phase"], "idle");
}

#[tokio::test]
async fn browser_ignores_console_cookies_rejects_guest_tokens_and_replay_then_revokes_live_socket()
{
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let auth = login(&s);
    let root = s.host().assets.join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.html"), "Work only").unwrap();
    std::fs::write(s.host().assets.join("index.html"), "Admin only").unwrap();
    let page = web(&s, "/work/", None, None).await;
    assert_eq!(page.text(), "Work only");
    assert!(
        page.headers[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store")
    );
    assert_eq!(
        web(&s, "/work/", None, Some(&auth)).await.text(),
        "Work only"
    );
    assert_eq!(
        web(&s, "/work/?token=guest", None, None).await.status,
        StatusCode::FORBIDDEN
    );
    let exchange =
        |code: Value| json!({"code":code,"device_name":"Test tab","requested_role":"viewer"});
    let attempt = |body| web(&s, "/work/auth", Some(body), None);
    assert_eq!(
        attempt(exchange(json!("guest"))).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        web(&s, "/work/signal", None, Some(&auth)).await.status,
        StatusCode::FORBIDDEN
    );
    let t = start(&s).await;
    let issued = post_json(
        &s,
        &s.connection,
        wire::BROWSER_PATH,
        request(&t, 2, json!({"op":"issue","seconds":60})),
    )
    .await
    .json();
    let code = issued["issued"]["token"].clone();
    assert!(code.is_string());
    let replay = post_json(
        &s,
        &s.connection,
        wire::BROWSER_PATH,
        request(&t, 2, json!({"op":"issue","seconds":60})),
    )
    .await
    .json();
    assert!(replay["issued"].is_null());
    assert_eq!(replay["grants"].as_array().unwrap().len(), 1);
    assert_eq!(
        attempt(json!({"code":code,"device_name":"Test tab","requested_role":"controller"}))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        web(&s, "/work/auth", Some(exchange(json!(""))), Some(&auth))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        attempt(exchange(json!("guest"))).await.status,
        StatusCode::FORBIDDEN
    );
    let reply = web(&s, "/work/auth", Some(exchange(code.clone())), Some(&auth)).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    let grant = reply.json();
    assert_ne!(grant["grant_token"], code);
    assert_eq!(
        attempt(exchange(code.clone())).await.status,
        StatusCode::FORBIDDEN
    );
    let (addr, server) = spawn_guest_ws_server(&s).await;
    let headers = format!("{GUEST_WS_HEADERS}Cookie: {}\r\n", auth.0);
    let mut unauthorized = Ws::connect_with(addr, "/work/signal", &headers).await;
    unauthorized.send(json!({"version":2,"type":"work-authenticate","grant_token":auth.0,"role":"viewer","generation":t.generation})).await;
    unauthorized.closed().await;
    let mut ws = Ws::connect_with(addr, "/work/signal", &headers).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant["grant_token"],"role":"viewer","generation":t.generation})).await;
    ws.expect("work-authenticated").await;
    ws.send(json!({"version":2,"type":"work-attach","generation":t.generation,"presentation_id":"apps"})).await;
    loop {
        let response = ws.next().await.unwrap();
        if response["type"] == "offer" {
            let offer = response["sdp"].as_str().unwrap();
            assert!(
                offer.contains("m=video")
                    && offer.contains("m=application")
                    && !offer.contains("m=audio")
            );
            use butterpollo_webrtc::sdp::{VideoCodec, testing};
            let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let local = udp.local_addr().unwrap();
            let mut client = testing::client(&testing::spec(VideoCodec::H264, false), local);
            let answer = testing::answer(&mut client, offer);
            ws.send(json!({"version":2,"type":"answer","sdp":answer}))
                .await;
            tokio::time::timeout(Duration::from_secs(8),async{
                use str0m::{Output,Input,Event,net::{Protocol,Receive}};
                use std::time::Instant;
                let mut buf=vec![0;65536];
                let mut ordered=None;
                loop{
                    match client.poll_output().unwrap(){
                        Output::Transmit(packet)=>{udp.send_to(&packet.contents,packet.destination).await.unwrap();}
                        Output::Timeout(until)=>{
                            let input=tokio::select!{
                                r=udp.recv_from(&mut buf)=>{
                                    let (n,from)=r.unwrap();
                                    let received=Receive::new(Protocol::Udp,from,local,&buf[..n]).unwrap();
                                    Input::Receive(Instant::now(),received)
                                }
                                _=tokio::time::sleep_until(until.into())=>Input::Timeout(Instant::now()),
                            };
                            client.handle_input(input).unwrap();
                        }
                        Output::Event(Event::ChannelOpen(id,label))=>{
                            assert_eq!(label,"work-control");
                            assert!(client.channel(id).unwrap().config().unwrap().ordered);
                            ordered=Some(id);
                        }
                        Output::Event(Event::ChannelData(data))=>{
                            assert_eq!(ordered,Some(data.id));
                            assert!(!data.binary);
                            assert_eq!(serde_json::from_slice::<Value>(&data.data).unwrap()["type"],"work-ready");
                            break;
                        }
                        _=>{}
                    }
                }
            }).await.unwrap();
            break;
        }
        assert_eq!(response["type"], "audience-updated");
    }
    let revoked = post_json(
        &s,
        &s.connection,
        wire::BROWSER_PATH,
        request(&t, 3, json!({"op":"revoke","token":code})),
    )
    .await;
    assert_eq!(revoked.status, StatusCode::OK);
    while let Some(message) = ws.next().await {
        assert_eq!(message["type"], "audience-updated");
    }
    server.abort();
}

fn add_viewing_device(s: &Setup, name: &str, uuid: &str) -> Connection {
    let identity = unused_test_identity(s.host());
    let client = Client {
        name: name.into(),
        cert: identity.certificate.clone(),
        uuid: uuid.into(),
        perm: VIEW_BIT,
        enabled: true,
        extra: Default::default(),
    };
    s.f.host
        .paired
        .write()
        .unwrap()
        .add(&s.f.host.paired_path, client)
        .unwrap();
    Connection {
        certificate: Some(identity.der.clone()),
        ..s.f.connection(true)
    }
}

fn other_controller(s: &Setup) -> Connection {
    let other = other_device(&s.f, VIEW_BIT, false);
    grant_device(
        s,
        "Other device",
        host::access::Grant {
            view: true,
            control: true,
            require_approval: false,
            ..Default::default()
        },
    );
    other
}

#[tokio::test]
async fn paired_handoff_replaces_the_controller_and_fences_the_old_ticket() {
    let s = Setup::with(VIEW_BIT);
    let first = start(&s).await;
    let other = other_controller(&s);
    let status = status_json(&s, &other).await;
    let handoff = session_body(
        "",
        1,
        first.generation,
        status["revision"].as_u64().unwrap(),
        json!({"action":"handoff"}),
    );
    let reply = post_json(&s, &other, wire::SESSION_PATH, handoff.clone()).await;
    assert_eq!(reply.status, StatusCode::OK);
    let second: wire::AttachmentTicket =
        serde_json::from_value(reply.json()["ticket"].clone()).unwrap();
    assert_eq!(second.role, wire::WorkRole::Control);
    assert_ne!(second.scope, "released");
    // The workstation and its apps survive. The attachment and its input
    // authority are replaced inside that same generation.
    assert_eq!(second.generation, first.generation);
    assert!(first.resume_binding.is_some() && second.resume_binding.is_some());
    assert!(first.resume_binding != second.resume_binding);
    assert!(second.attachment_token != first.attachment_token);
    let retry = post_json(&s, &other, wire::SESSION_PATH, handoff).await;
    assert!(retry.json() == reply.json());
    post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&first, 2, json!({"op":"list"})),
    )
    .await
    .assert_error(409, "not_session_owner");
    let list = post_json(
        &s,
        &other,
        wire::APPS_PATH,
        request(&second, 2, json!({"op":"list"})),
    )
    .await;
    assert_eq!(list.status, StatusCode::OK);
}

#[tokio::test]
async fn continue_here_with_a_viewer_handles_live_and_departed_controllers() {
    for (disconnect_first, action) in [(false, "handoff"), (true, "handoff"), (true, "resume")] {
        let s = Setup::with(VIEW_BIT);
        let owner = start(&s).await;
        let other = other_controller(&s);
        let spectator = add_viewing_device(&s, "Viewer", "watcher-device");
        let key = grant_device(&s, "Viewer", host::access::Grant::view_only());
        let invite = post_json(
            &s,
            &s.connection,
            wire::VIEWERS_PATH,
            request(&owner, 2, json!({"op":"invite","device":key})),
        )
        .await;
        let joined = post_json(
            &s,
            &spectator,
            wire::SESSION_PATH,
            session_body(
                "",
                1,
                owner.generation,
                invite.json()["revision"].as_u64().unwrap(),
                json!({"action":"watch"}),
            ),
        )
        .await;
        assert_eq!(joined.json()["ticket"]["role"], "viewer");
        if disconnect_first {
            let rev = status_revision(&s, &s.connection).await;
            let release = disconnect_owner(&s, &owner, 3, rev).await;
            assert_eq!(release.json()["ticket"]["scope"], "released");
        }
        let status = status_json(&s, &other).await;
        let reply = post_json(
            &s,
            &other,
            wire::SESSION_PATH,
            session_body(
                "",
                1,
                owner.generation,
                status["revision"].as_u64().unwrap(),
                json!({"action":action}),
            ),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let next: wire::AttachmentTicket =
            serde_json::from_value(reply.json()["ticket"].clone()).unwrap();
        assert_eq!(next.role, wire::WorkRole::Control);
        assert!(owner.resume_binding != next.resume_binding);
        // The new controller can see and remove the original live visit.
        // No second invitation or broader presentation is needed.
        let listed = post_json(
            &s,
            &other,
            wire::VIEWERS_PATH,
            request(&next, 2, json!({"op":"list"})),
        )
        .await;
        let eligible = listed.json()["invitees"].as_array().unwrap().clone();
        assert!(eligible.iter().all(|v| v["name"] != "Viewer"));
        let audience = listed.json()["viewers"].as_array().unwrap().clone();
        assert_eq!(audience.len(), 1);
        assert_eq!(audience[0]["device"], "Viewer");
        let visit = audience[0]["visit"].as_u64().unwrap();
        post_json(
            &s,
            &other,
            wire::VIEWERS_PATH,
            request(&next, 3, json!({"op":"invite","device":key})),
        )
        .await
        .assert_error(403, "permission_required");
        let removed = post_json(
            &s,
            &other,
            wire::VIEWERS_PATH,
            request(&next, 4, json!({"op":"remove","viewer":visit})),
        )
        .await;
        assert_eq!(removed.json()["viewers"], json!([]));
        assert!(
            removed.json()["invitees"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == "Viewer")
        );
    }
}

#[tokio::test]
async fn only_an_invited_paired_viewer_can_watch_and_removal_retires_the_visit() {
    let s = Setup::with(VIEW_BIT);
    let owner = start(&s).await;
    let other = other_device(&s.f, VIEW_BIT, true);
    let key = grant_device(&s, "Other device", host::access::Grant::view_only());
    let watch = |id, rev| {
        post_json(
            &s,
            &other,
            wire::SESSION_PATH,
            session_body("", id, owner.generation, rev, json!({"action":"watch"})),
        )
    };
    let revision = status_revision(&s, &other).await;
    watch(1, revision)
        .await
        .assert_error(403, "permission_required");
    let viewers = |id, op| {
        post_json(
            &s,
            &s.connection,
            wire::VIEWERS_PATH,
            request(&owner, id, op),
        )
    };
    let eligible = viewers(2, json!({"op":"list"})).await.json();
    assert_eq!(eligible["invitees"].as_array().unwrap().len(), 1);
    let choice = &eligible["invitees"][0];
    assert_eq!(choice["name"], "Other device");
    assert_eq!(choice["invited"], false);
    let handle = choice["device"].as_str().unwrap();
    assert!(!handle.is_empty());
    assert!(!eligible.to_string().contains(&key));
    assert!(!eligible.to_string().contains(&owner.attachment_token));
    viewers(3, json!({"op":"invite","device":"unlisted-device"}))
        .await
        .assert_error(403, "permission_required");
    let invitation = viewers(4, json!({"op":"invite","device":handle})).await;
    assert_eq!(invitation.status, StatusCode::OK, "{}", invitation.text());
    assert_eq!(invitation.json()["invitees"][0]["invited"], true);
    let joined = watch(2, invitation.json()["revision"].as_u64().unwrap()).await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());
    let viewer: wire::AttachmentTicket =
        serde_json::from_value(joined.json()["ticket"].clone()).unwrap();
    assert_eq!(viewer.role, wire::WorkRole::Viewer);
    assert!(viewer.resume_binding.is_none());
    post_json(
        &s,
        &other,
        wire::MANAGE_PATH,
        request(&viewer, 3, json!({"op":"list_processes"})),
    )
    .await
    .assert_error(403, "permission_required");
    let audience = post_json(
        &s,
        &other,
        wire::VIEWERS_PATH,
        request(&viewer, 4, json!({"op":"list"})),
    )
    .await;
    assert_eq!(audience.status, StatusCode::OK, "{}", audience.text());
    assert!(audience.json().get("invitees").is_none());
    let list = viewers(5, json!({"op":"list"})).await.json();
    assert_eq!(list["invitees"], json!([]));
    viewers(6, json!({"op":"invite","device":handle}))
        .await
        .assert_error(403, "permission_required");
    let visit = list["viewers"][0]["visit"].as_u64().unwrap();
    let removed = viewers(7, json!({"op":"remove","viewer":visit})).await;
    assert_eq!(removed.json()["viewers"], json!([]));
    assert_eq!(removed.json()["invitees"], eligible["invitees"]);
    watch(5, removed.json()["revision"].as_u64().unwrap())
        .await
        .assert_error(403, "permission_required");
    post_json(
        &s,
        &other,
        wire::APPS_PATH,
        request(&viewer, 6, json!({"op":"list"})),
    )
    .await
    .assert_error(409, "not_session_owner");
    // Older clients may still identify the same eligible device by its Work key.
    let legacy = viewers(8, json!({"op":"invite","device":key})).await;
    assert_eq!(legacy.status, StatusCode::OK, "{}", legacy.text());
    assert_eq!(legacy.json()["invitees"][0]["invited"], true);
}

#[tokio::test]
async fn emergency_disconnect_fences_access_and_preserves_the_child_session() {
    let s = Setup::with(VIEW_BIT);
    let auth = login(&s);
    let owner = start(&s).await;
    let snapshot = web(&s, "/api/workstations", None, Some(&auth)).await.json();
    let result = web(&s, "/api/workstations",
        Some(json!({"op":"emergency_disconnect", "expected_revision":snapshot["access"]["revision"]})),
        Some(&auth)).await;
    assert_eq!(result.status, StatusCode::OK, "{}", result.text());
    let endpoint = s.host().workspaces.get().unwrap();
    let control = endpoint.local_control().unwrap();
    assert!(control.requires_local_approval() || control.disconnect_pending());
    tokio::time::timeout(Duration::from_secs(10), async {
        while control.disconnect_pending() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let status = web(&s, "/api/workstations", None, Some(&auth)).await.json();
    assert_eq!(status["session"]["phase"], "detached");
    assert!(status["session"]["controller"].is_null());
    assert_eq!(status["access"]["emergency"], "approval_required");
    assert_eq!(status["processes"][0]["pid"], 42);
    let stale = post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&owner, 2, json!({"op":"list"})),
    )
    .await;
    assert_ne!(stale.status, StatusCode::OK);
}

#[tokio::test]
async fn workstation_windows_policy_rejects_claimed_isolation_before_registration() {
    let s = Setup::with(ALL);
    let bind = "127.0.0.1".parse().unwrap();
    let policy = s.host().directory.join("workstation-windows.json");
    std::fs::write(&policy,br#"{"enabled":true,"port":55421,"applications":[{"id":1,"path":"app.exe"}],"evidence":true}"#).unwrap();
    services::start(s.host(), bind, Arc::new(Peers::new(bind)));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !services::readiness(&s.host().directory).starts_with("Review") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(s.host().work_runtime.get().is_none() && s.host().workspaces.get().is_none());
    let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
    let capabilities: Capabilities = serde_json::from_slice(&caps.body).unwrap();
    assert!(
        !capabilities
            .features
            .iter()
            .any(|k| k == feature::WORKSTATION_CONTROL)
    );
    for (method, path) in routes() {
        call(&s, &s.connection, method, path, b"{}")
            .await
            .assert_error(403, "permission_required");
    }
}

#[tokio::test]
async fn switch_presentation_enforces_capability_viewer_consent_and_atomic_disconnect() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();

    // 1. Without verified desktop capture, switching to desktop is cleanly refused.
    {
        let s = Setup::with(VIEW_BIT);
        let owner = start(&s).await;
        let rev = status_revision(&s, &s.connection).await;
        let refused = post_json(
            &s,
            &s.connection,
            wire::SESSION_PATH,
            session_body(
                &owner.attachment_token,
                2,
                owner.generation,
                rev,
                json!({"action":"switch_presentation","target":"desktop","disconnect_viewers":true}),
            ),
        )
        .await;
        assert_eq!(refused.status, StatusCode::OK, "{}", refused.text());
        assert_eq!(refused.json()["result"], "refused");
        assert_eq!(refused.json()["reason"], "not_permitted");
    }

    // 2. With verified desktop capture, mixed native + connected browser viewers,
    // pending grants/invitations, failure injection, same-target no-op, replay, and
    // atomic disconnect are all enforced end to end.
    let s = Setup::with(VIEW_BIT);
    let fail_next_prepare = register_stub_with(&s, true, false);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;
    assert_eq!(owner.scope, "apps");

    // Same-target no-op when already on Apps with an empty audience does not bump revision.
    let rev_before = status_revision(&s, &s.connection).await;
    let same_apps = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            2,
            owner.generation,
            rev_before,
            json!({"action":"switch_presentation","target":"apps"}),
        ),
    )
    .await;
    assert_eq!(same_apps.status, StatusCode::OK);
    assert_eq!(same_apps.json()["ticket"]["scope"], "apps");
    assert_eq!(status_revision(&s, &s.connection).await, rev_before);

    // Pair three additional devices: one joins as a live native viewer, two hold pending invitations
    // (one proves survival after failed prepare, one proves expiry after successful Desktop switch).
    let other = other_device(&s.f, VIEW_BIT, true);
    let third = add_viewing_device(&s, "Third device", "third-device");
    let fourth = add_viewing_device(&s, "Fourth device", "fourth-device");
    let other_key = grant_device(&s, "Other device", host::access::Grant::view_only());
    let third_key = grant_device(&s, "Third device", host::access::Grant::view_only());
    let fourth_key = grant_device(&s, "Fourth device", host::access::Grant::view_only());
    let invited = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 3, json!({"op":"invite","device":other_key})),
    )
    .await;
    assert_eq!(invited.status, StatusCode::OK, "{}", invited.text());
    let joined = post_json(
        &s,
        &other,
        wire::SESSION_PATH,
        session_body(
            "",
            1,
            owner.generation,
            invited.json()["revision"].as_u64().unwrap(),
            json!({"action":"watch"}),
        ),
    )
    .await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());
    let viewer: wire::AttachmentTicket =
        serde_json::from_value(joined.json()["ticket"].clone()).unwrap();

    // Leave two paired devices with pending native invitations.
    assert_eq!(
        post_json(
            &s,
            &s.connection,
            wire::VIEWERS_PATH,
            request(&owner, 4, json!({"op":"invite","device":third_key})),
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        post_json(
            &s,
            &s.connection,
            wire::VIEWERS_PATH,
            request(&owner, 5, json!({"op":"invite","device":fourth_key})),
        )
        .await
        .status,
        StatusCode::OK
    );

    // Issue three browser viewer grants: one connects over /work/signal, one proves survival
    // across a failed prepare, and one stays pending to prove expiry after Desktop commit.
    let live_browser_code = issue_browser_code(&s, &owner, 6).await;
    let survived_browser_code = issue_browser_code(&s, &owner, 7).await;
    let pending_browser_code = issue_browser_code(&s, &owner, 8).await;
    let browser_grant_token = exchange_browser_ok(
        &s,
        &live_browser_code,
        "Browser viewer",
        "viewer",
    )
    .await["grant_token"]
        .clone();
    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":browser_grant_token,"role":"viewer","generation":owner.generation})).await;
    ws.expect("work-authenticated").await;

    // Both GET /workstation/status and POST /workstation/viewers expose the complete
    // mixed audience (native viewer + connected browser viewer) with discoverable visit IDs.
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["viewers"].as_array().unwrap().len(), 2);
    let list = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 9, json!({"op":"list"})),
    )
    .await
    .json();
    let entries = list["viewers"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    let native_visit = entries
        .iter()
        .find(|v| v["device"] != "Browser viewer")
        .unwrap()["visit"]
        .as_u64()
        .unwrap();
    let browser_visit = entries
        .iter()
        .find(|v| v["device"] == "Browser viewer")
        .unwrap()["visit"]
        .as_u64()
        .unwrap();
    let rev = list["revision"].as_u64().unwrap();

    // Switching to desktop with no decision is refused cleanly.
    let unconfirmed = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            10,
            owner.generation,
            rev,
            json!({"action":"switch_presentation","target":"desktop"}),
        ),
    )
    .await;
    assert_eq!(unconfirmed.status, StatusCode::OK);
    assert_eq!(unconfirmed.json()["result"], "refused");
    assert_eq!(unconfirmed.json()["reason"], "confirm_required");

    // Reauthorizing only the native viewer (omitting the connected browser viewer) is refused.
    let partial = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            11,
            owner.generation,
            rev,
            json!({"action":"switch_presentation","target":"desktop","reauthorize_viewers":[native_visit]}),
        ),
    )
    .await;
    assert_eq!(partial.status, StatusCode::OK);
    assert_eq!(partial.json()["result"], "refused");
    assert_eq!(partial.json()["reason"], "revision_conflict");

    // Failure injection during prepare_presentation with disconnect_viewers: true must fail
    // transactionally: revision, Apps scope, both live visit IDs, pending browser grants,
    // and pending native invitations all remain intact!
    fail_next_prepare.store(true, Ordering::Release);
    post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            12,
            owner.generation,
            rev,
            json!({"action":"switch_presentation","target":"desktop","disconnect_viewers":true}),
        ),
    )
    .await
    .assert_error(503, "temporarily_unavailable");
    // Revision is unchanged and live presentation is still Apps (no-op Apps switch preserves revision).
    let apps_check = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            13,
            owner.generation,
            rev,
            json!({"action":"switch_presentation","target":"apps"}),
        ),
    )
    .await;
    assert_eq!(apps_check.status, StatusCode::OK, "{}", apps_check.text());
    assert_eq!(apps_check.json()["ticket"]["scope"], "apps");
    let after_fail = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 14, json!({"op":"list"})),
    )
    .await
    .json();
    assert_eq!(after_fail["revision"].as_u64().unwrap(), rev);
    let after_fail_visits: std::collections::BTreeSet<u64> = after_fail["viewers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["visit"].as_u64().unwrap())
        .collect();
    assert_eq!(
        after_fail_visits,
        std::collections::BTreeSet::from([native_visit, browser_visit])
    );
    assert_eq!(
        post_json(
            &s,
            &other,
            wire::APPS_PATH,
            request(&viewer, 2, json!({"op":"list"})),
        )
        .await
        .status,
        StatusCode::OK
    );
    // Prove pending browser grants survived the failure (exchanging without connecting keeps audience = 2).
    assert_eq!(
        exchange_browser(&s, &survived_browser_code, "Survived tab", "viewer")
            .await
            .status,
        StatusCode::OK
    );
    // Prove pending native invitations survived the failure (`fourth` joins cleanly, then is removed).
    let fourth_joined = post_json(
        &s,
        &fourth,
        wire::SESSION_PATH,
        session_body("", 1, owner.generation, rev, json!({"action":"watch"})),
    )
    .await;
    assert_eq!(
        fourth_joined.status,
        StatusCode::OK,
        "{}",
        fourth_joined.text()
    );
    assert!(
        fourth_joined.json()["ticket"].is_object(),
        "{}",
        fourth_joined.text()
    );
    let with_fourth = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 15, json!({"op":"list"})),
    )
    .await
    .json();
    let fourth_visit = with_fourth["viewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["device"] == "Fourth device")
        .unwrap()["visit"]
        .as_u64()
        .unwrap();
    let removed_fourth = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 16, json!({"op":"remove","viewer":fourth_visit})),
    )
    .await
    .json();

    // Reauthorizing the complete mixed audience succeeds, keeps both connected viewers alive,
    // and expires the pending unredeemed browser grant and pending native invitation.
    let rev = removed_fourth["revision"].as_u64().unwrap();
    let reauth_body = session_body(
        &owner.attachment_token,
        17,
        owner.generation,
        rev,
        json!({"action":"switch_presentation","target":"desktop","reauthorize_viewers":[native_visit, browser_visit]}),
    );
    let reauth = post_json(&s, &s.connection, wire::SESSION_PATH, reauth_body.clone()).await;
    assert_eq!(reauth.status, StatusCode::OK, "{}", reauth.text());
    assert_eq!(reauth.json()["result"], "ticket");
    assert_eq!(reauth.json()["ticket"]["scope"], "desktop");
    assert_eq!(
        post_json(&s, &s.connection, wire::SESSION_PATH, reauth_body.clone())
            .await
            .json(),
        reauth.json()
    );
    // Pending unredeemed browser code and pending native invitation were invalidated.
    assert_eq!(
        exchange_browser(&s, &pending_browser_code, "Late tab", "viewer")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let desktop_rev = status_revision(&s, &s.connection).await;
    post_json(
        &s,
        &third,
        wire::SESSION_PATH,
        session_body(
            "",
            1,
            owner.generation,
            desktop_rev,
            json!({"action":"watch"}),
        ),
    )
    .await
    .assert_error(403, "permission_required");
    // Both exact reauthorized visit IDs (native + connected browser) remain active!
    let list_after_reauth = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 18, json!({"op":"list"})),
    )
    .await
    .json();
    let reauth_visits: std::collections::BTreeSet<u64> = list_after_reauth["viewers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["visit"].as_u64().unwrap())
        .collect();
    assert_eq!(
        reauth_visits,
        std::collections::BTreeSet::from([native_visit, browser_visit])
    );
    assert_eq!(
        post_json(
            &s,
            &other,
            wire::APPS_PATH,
            request(&viewer, 3, json!({"op":"list"})),
        )
        .await
        .status,
        StatusCode::OK
    );

    // Same-target no-op while already on Desktop with populated audience does NOT demand
    // fresh consent, disconnect viewers, or increment the revision.
    let same_desktop = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            19,
            owner.generation,
            desktop_rev,
            json!({"action":"switch_presentation","target":"desktop"}),
        ),
    )
    .await;
    assert_eq!(same_desktop.status, StatusCode::OK);
    assert_eq!(same_desktop.json()["ticket"]["scope"], "desktop");
    assert_eq!(status_revision(&s, &s.connection).await, desktop_rev);

    // Switch back to Apps, then verify replaying the earlier desktop request_id returns
    // its cached historical receipt without mutating the current Apps presentation.
    let back_to_apps = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            20,
            owner.generation,
            desktop_rev,
            json!({"action":"switch_presentation","target":"apps"}),
        ),
    )
    .await;
    assert_eq!(
        back_to_apps.status,
        StatusCode::OK,
        "{}",
        back_to_apps.text()
    );
    assert_eq!(back_to_apps.json()["ticket"]["scope"], "apps");
    let apps_rev = status_revision(&s, &s.connection).await;
    let replayed = post_json(&s, &s.connection, wire::SESSION_PATH, reauth_body).await;
    assert_eq!(replayed.json(), reauth.json());
    assert_eq!(status_revision(&s, &s.connection).await, apps_rev);

    // Switching to Desktop with disconnect_viewers: true atomically disconnects BOTH
    // the native viewer and the connected browser viewer.
    let disconnected = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            21,
            owner.generation,
            apps_rev,
            json!({"action":"switch_presentation","target":"desktop","disconnect_viewers":true}),
        ),
    )
    .await;
    assert_eq!(
        disconnected.status,
        StatusCode::OK,
        "{}",
        disconnected.text()
    );
    assert_eq!(disconnected.json()["ticket"]["scope"], "desktop");
    let list_after = post_json(
        &s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(&owner, 22, json!({"op":"list"})),
    )
    .await
    .json();
    assert_eq!(list_after["viewers"], json!([]));
    post_json(
        &s,
        &other,
        wire::APPS_PATH,
        request(&viewer, 4, json!({"op":"list"})),
    )
    .await
    .assert_error(409, "not_session_owner");
    while let Some(msg) = ws.next().await {
        assert_eq!(msg["type"], "audience-updated");
    }
    server.abort();
}

#[tokio::test]
async fn browser_desktop_switch_clears_pending_native_invitations() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let _fail = register_stub_with(&s, true, true);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;

    // Invite a paired viewer (leaving a pending native invitation).
    let other = other_device(&s.f, VIEW_BIT, true);
    let other_key = grant_device(&s, "Other device", host::access::Grant::view_only());
    assert_eq!(
        post_json(
            &s,
            &s.connection,
            wire::VIEWERS_PATH,
            request(&owner, 2, json!({"op":"invite","device":other_key})),
        )
        .await
        .status,
        StatusCode::OK
    );

    // Delegate control to a browser controller and switch to Desktop from /work/signal.
    let code = issue_browser_code(&s, &owner, 3).await;
    let grant_token =
        exchange_browser_ok(&s, &code, "Browser ctrl", "controller").await["grant_token"].clone();
    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"controller","generation":owner.generation})).await;
    ws.expect("work-authenticated").await;
    ws.send(json!({"version":2,"type":"work-switch-presentation","generation":owner.generation,"presentation_id":"desktop","disconnect_viewers":true})).await;
    let changed = loop {
        let msg = ws.next().await.unwrap();
        if msg["type"] == "presentation-changed" {
            break msg;
        }
    };
    assert_eq!(changed["presentation_id"], "desktop");

    // The pending native invitation issued under Apps must have been cleared.
    let rev = status_revision(&s, &other).await;
    post_json(
        &s,
        &other,
        wire::SESSION_PATH,
        session_body("", 1, owner.generation, rev, json!({"action":"watch"})),
    )
    .await
    .assert_error(403, "permission_required");
    server.abort();
}

#[tokio::test]
async fn browser_invitations_and_exchanged_viewers_cannot_inherit_a_replacement_grant() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    for revoke_first in [false, true] {
        let s = Setup::with(VIEW_BIT);
        let owner = start(&s).await;
        let mut codes = Vec::new();
        for id in [2, 3] {
            let reply = post_json(
                &s,
                &s.connection,
                wire::BROWSER_PATH,
                request(&owner, id, json!({"op":"issue","seconds":60})),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK);
            codes.push(reply.json()["issued"]["token"].as_str().unwrap().to_owned());
        }
        let viewer = |code: &str| json!({"code":code,"device_name":"Pending viewer","requested_role":"viewer"});
        let exchange = web(&s, "/work/auth", Some(viewer(&codes[0])), None).await;
        assert_eq!(exchange.status, StatusCode::OK);
        let token = exchange.json()["grant_token"].clone();
        // The pending browser membership now keeps the shared surface live
        // without the original paired socket. Change only the grant journal.
        let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
            .await
            .json();
        disconnect_owner(&s, &owner, 4, status["revision"].as_u64().unwrap()).await;
        let clients = std::slice::from_ref(&s.client);
        let save = |grant| {
            let store = &s.host().work_access;
            let snap = store.snapshot(clients).unwrap();
            store
                .update(
                    clients,
                    host::access::Update::Grant {
                        id: snap.devices[0].id.clone(),
                        expected_revision: snap.revision,
                        grant,
                    },
                )
                .unwrap();
        };
        if revoke_first {
            save(host::access::Grant::default());
        }
        save(host::access::Grant {
            view: true,
            control: true,
            ..Default::default()
        });
        assert_eq!(
            web(&s, "/work/auth", Some(viewer(&codes[1])), None)
                .await
                .status,
            StatusCode::FORBIDDEN
        );

        let (addr, server) = spawn_guest_ws_server(&s).await;
        let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
        ws.send(
            json!({"version":2,"type":"work-authenticate","grant_token":token,
            "role":"viewer","generation":owner.generation}),
        )
        .await;
        ws.closed().await;
        let status = status_json(&s, &s.connection).await;
        assert!(status["viewers"].as_array().unwrap().is_empty());
        assert_eq!(status["phase"], "detached");
        server.abort();
    }
}

#[tokio::test]
async fn browser_viewer_continues_after_paired_publisher_disconnects_without_control() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let _fail = register_stub_with(&s, false, false);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;
    let code = issue_browser_code(&s, &owner, 2).await;
    let grant_token =
        exchange_browser_ok(&s, &code, "Browser viewer", "viewer").await["grant_token"].clone();
    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"viewer","generation":owner.generation})).await;
    ws.expect("work-authenticated").await;

    // The paired publisher disconnects normally. The invited browser viewer
    // must remain attached to the shared presentation within its own grant
    // lifetime, and must never become the controller.
    let rev = status_revision(&s, &s.connection).await;
    let disconnected = disconnect_owner(&s, &owner, 3, rev).await;
    assert_eq!(disconnected.json()["result"], "ticket");
    assert_eq!(disconnected.json()["ticket"]["scope"], "released");
    assert!(
        disconnected.json()["ticket"]
            .get("resume_binding")
            .is_none()
    );

    ws.send(json!({"version":2,"type":"work-attach","generation":owner.generation,"presentation_id":"apps"})).await;
    let offer = loop {
        let message = ws.next().await.unwrap();
        if message["type"] == "offer" {
            break message;
        }
        assert_eq!(message["type"], "audience-updated");
    };
    assert!(offer["sdp"].as_str().unwrap().contains("m=video"));
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert!(
        status["viewers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["device"] == "Browser viewer" && v["role"] == "viewer")
    );

    // A viewer cannot execute a controller-only command even after the
    // paired publisher is gone.
    ws.send(json!({"version":2,"type":"work-switch-presentation","generation":owner.generation,"presentation_id":"desktop","disconnect_viewers":true})).await;
    ws.closed().await;
    server.abort();
}

#[tokio::test]
async fn pending_browser_viewer_join_does_not_block_desktop_switch_and_is_retired() {
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let (_fail, stub) = register_stub_with_tracked(&s, true, true);
    grant_owner_control(&s);
    let owner = start_granted(&s).await;

    // Exchange a viewer code but never authenticate or work-attach: the host
    // holds a synthetic viewer attachment while no viewer is listed.
    let code = issue_browser_code(&s, &owner, 2).await;
    let _ = exchange_browser_ok(&s, &code, "Pending viewer", "viewer").await;
    assert!(stub.browser_viewer.lock().unwrap().is_some());
    let status = status_json(&s, &s.connection).await;
    assert!(status["viewers"].as_array().unwrap().is_empty());

    // With nobody listed, the client cannot ask for viewer consent, so the
    // switch must succeed without a decision and retire the pending join.
    let switched = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &owner.attachment_token,
            3,
            owner.generation,
            status["revision"].as_u64().unwrap(),
            json!({"action":"switch_presentation","target":"desktop"}),
        ),
    )
    .await;
    assert_eq!(switched.status, StatusCode::OK, "{}", switched.text());
    assert_eq!(switched.json()["result"], "ticket", "{}", switched.text());
    assert_eq!(switched.json()["ticket"]["scope"], "desktop");
    assert!(stub.browser_viewer.lock().unwrap().is_none());
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["phase"], "active");
    assert_eq!(status["caller"]["control"], true);
    assert!(status["viewers"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn browser_viewer_incomplete_join_times_out_without_affecting_owner_or_attached_join() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let (_fail, stub) = register_stub_with_tracked(&s, false, true);
    grant_owner_control(&s);
    let owner = start_granted(&s).await;

    // A viewer that only exchanges /work/auth creates a synthetic membership
    // whose monotonic exchange-to-work-attach window is bounded independently
    // of the requested 60 s grant lifetime.
    let code = issue_browser_code(&s, &owner, 2).await;
    let expired_token =
        exchange_browser_ok(&s, &code, "Exchange only", "viewer").await["grant_token"].clone();
    assert!(stub.browser_viewer.lock().unwrap().is_some());

    let expire_joins = || {
        s.host()
            .work_runtime
            .get()
            .unwrap()
            .browser(
                s.host(),
                butterpollo_stream::workstation::runtime::BrowserCommand::TestExpireViewerJoins,
            )
            .unwrap()
    };
    expire_joins();
    assert!(stub.browser_viewer.lock().unwrap().is_none());

    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut stale = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    stale.send(json!({"version":2,"type":"work-authenticate","grant_token":expired_token,"role":"viewer","generation":owner.generation})).await;
    tokio::time::timeout(Duration::from_secs(5), stale.closed())
        .await
        .expect("an expired exchange cannot authenticate");

    // The paired owner grant and its operations are untouched.
    let status = status_json(&s, &s.connection).await;
    assert_eq!(status["phase"], "active");
    assert_eq!(status["caller"]["control"], true);
    assert_eq!(
        post_json(
            &s,
            &s.connection,
            wire::APPS_PATH,
            request(&owner, 3, json!({"op":"list"})),
        )
        .await
        .status,
        StatusCode::OK
    );

    // Authentication alone does not extend the exchange deadline.
    let auth_code = issue_browser_code(&s, &owner, 4).await;
    let auth_token =
        exchange_browser_ok(&s, &auth_code, "Auth only", "viewer").await["grant_token"].clone();
    let mut auth_ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    auth_ws.send(json!({"version":2,"type":"work-authenticate","grant_token":auth_token,"role":"viewer","generation":owner.generation})).await;
    auth_ws.expect("work-authenticated").await;
    expire_joins();
    assert!(stub.browser_viewer.lock().unwrap().is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = auth_ws.next().await {
            assert_eq!(message["type"], "audience-updated");
            assert_eq!(message["version"], 2);
        }
    })
    .await
    .expect("an authenticated viewer that never work-attached times out");
    let status = status_json(&s, &s.connection).await;
    assert_eq!(status["phase"], "active");
    assert!(status["viewers"].as_array().unwrap().is_empty());

    // A fresh viewer exchange is admitted, and after work-attach the original
    // grant lifetime applies instead of the join window.
    let fresh_code = issue_browser_code(&s, &owner, 5).await;
    let fresh_token =
        exchange_browser_ok(&s, &fresh_code, "Fresh viewer", "viewer").await["grant_token"].clone();
    assert!(stub.browser_viewer.lock().unwrap().is_some());
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":fresh_token,"role":"viewer","generation":owner.generation})).await;
    ws.expect("work-authenticated").await;
    ws.send(json!({"version":2,"type":"work-attach","generation":owner.generation,"presentation_id":"apps"})).await;
    let offer = loop {
        let message = ws.next().await.unwrap();
        if message["type"] == "offer" {
            break message;
        }
        assert_eq!(message["type"], "audience-updated");
    };
    assert!(offer["sdp"].as_str().unwrap().contains("m=video"));

    expire_joins();
    assert!(stub.browser_viewer.lock().unwrap().is_some());
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert!(
        status["viewers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["device"] == "Fresh viewer" && v["role"] == "viewer")
    );
    server.abort();
}

async fn expect_browser_handoff(ws: &mut butterpollo_webrtc::test_support::Ws, generation: u64) {
    // Audience changes may already be queued on the open signaling socket.
    loop {
        let message = ws.next().await.expect("handoff acknowledgment");
        assert_eq!(message["version"], 2);
        if message["type"] == "handoff-complete" {
            assert_eq!(message["generation"], generation);
            break;
        }
        assert_eq!(message["type"], "audience-updated");
    }
    ws.closed().await;
}

#[tokio::test]
async fn browser_controller_requires_approval_fences_holder_and_hands_off_truthfully() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let (_fail, stub) = register_stub_with_tracked(&s, true, true);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;
    let first = issue_browser_code(&s, &owner, 2).await;
    let exchanged_json = exchange_browser_ok(&s, &first, "Browser controller", "controller").await;
    assert_eq!(exchanged_json["role"], "controller");
    assert_eq!(exchanged_json["generation"], owner.generation);
    let grant_token = exchanged_json["grant_token"].clone();

    // A second controller invitation cannot be redeemed while the first is
    // approved or active.
    let second = issue_browser_code(&s, &owner, 3).await;
    assert_eq!(
        exchange_browser(&s, &second, "Second controller", "controller")
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    let (addr, server) = spawn_guest_ws_server(&s).await;
    let before = stub.admitted.lock().unwrap().len();
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"controller","generation":owner.generation})).await;
    ws.expect("work-authenticated").await;
    let admitted = stub.admitted.lock().unwrap().clone();
    assert_eq!(admitted.len(), before + 1);
    assert!(admitted.iter().any(
        |(_, generation, role)| *generation == owner.generation && *role == host::Role::Control
    ));

    // The paired publisher is fenced while the browser holds control.
    post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&owner, 4, json!({"op":"list"})),
    )
    .await
    .assert_error(409, "session_busy");

    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    for (id, action) in [
        json!({"action":"end","confirm_end":true}),
        json!({"action":"restart","confirm_restart":true}),
        json!({"action":"disconnect"}),
        json!({"action":"handoff"}),
    ]
    .into_iter()
    .enumerate()
    {
        post_json(
            &s,
            &s.connection,
            wire::SESSION_PATH,
            session_body(
                &owner.attachment_token,
                40 + id as u64,
                owner.generation,
                status["revision"].as_u64().unwrap(),
                action,
            ),
        )
        .await
        .assert_error(409, "session_busy");
    }

    // A truthful handoff releases the browser holder and confirms only then.
    ws.send(json!({"version":2,"type":"work-handoff","generation":owner.generation}))
        .await;
    expect_browser_handoff(&mut ws, owner.generation).await;

    // Releasing the browser holder retired the old attachment and input
    // generation. The paired publisher resumes through a fresh attachment.
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["phase"], "detached");
    let resumed = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            "",
            5,
            status["generation"].as_u64().unwrap(),
            status["revision"].as_u64().unwrap(),
            json!({"action":"resume"}),
        ),
    )
    .await;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
    let owner: wire::AttachmentTicket =
        serde_json::from_value(resumed.json()["ticket"].clone()).unwrap();
    assert_eq!(owner.role, wire::WorkRole::Control);
    let listed = post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&owner, 6, json!({"op":"list"})),
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());

    // A fresh browser controller can be admitted after the release.
    let third = issue_browser_code(&s, &owner, 7).await;
    let grant_token = exchange_browser_ok(&s, &third, "Replacement controller", "controller").await
        ["grant_token"]
        .clone();
    let before = stub.admitted.lock().unwrap().len();
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"controller","generation":owner.generation})).await;
    ws.expect("work-authenticated").await;
    assert_eq!(stub.admitted.lock().unwrap().len(), before + 1);
    // Stale generations are rejected and fence the browser socket.
    ws.send(json!({"version":2,"type":"work-handoff","generation":owner.generation + 1}))
        .await;
    // The authentication broadcast can precede the refusal. No command
    // acknowledgment or further control message may follow it.
    while let Some(message) = ws.next().await {
        assert_eq!(message["type"], "audience-updated");
        assert_eq!(message["version"], 2);
    }
    // Closing the rejected holder releases the decision and holder
    // attachment so the paired publisher is not left locked out.
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["phase"], "detached");
    let resumed = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            "",
            8,
            status["generation"].as_u64().unwrap(),
            status["revision"].as_u64().unwrap(),
            json!({"action":"resume"}),
        ),
    )
    .await;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
    let owner: wire::AttachmentTicket =
        serde_json::from_value(resumed.json()["ticket"].clone()).unwrap();
    let listed = post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&owner, 9, json!({"op":"list"})),
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    server.abort();
}

#[tokio::test]
async fn browser_controller_readmits_after_paired_disconnect_and_releases_on_handoff() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let (_fail, stub) = register_stub_with_tracked(&s, true, true);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;
    let code = issue_browser_code(&s, &owner, 2).await;
    let rev = status_revision(&s, &s.connection).await;
    disconnect_owner(&s, &owner, 3, rev).await;

    // The invite has no live published surface to watch. A denied
    // viewer exchange cannot use up the locally approved takeover option.
    assert_eq!(
        exchange_browser(&s, &code, "Viewer", "viewer").await.status,
        StatusCode::FORBIDDEN
    );
    let exchanged_json = exchange_browser_ok(&s, &code, "Browser takeover", "controller").await;
    let generation = exchanged_json["generation"].as_u64().unwrap();
    assert!(generation > owner.generation);
    let grant_token = exchanged_json["grant_token"].clone();
    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"controller","generation":generation})).await;
    ws.expect("work-authenticated").await;
    let admitted = stub.admitted.lock().unwrap().clone();
    assert!(admitted.iter().any(|(_, member_generation, role)| {
        *member_generation == generation && *role == host::Role::Control
    }));
    ws.send(
        json!({"version":2,"type":"work-attach","generation":generation,"presentation_id":"apps"}),
    )
    .await;
    let offer = loop {
        let message = ws.next().await.unwrap();
        if message["type"] == "offer" {
            break message;
        }
        assert_eq!(message["type"], "audience-updated");
    };
    assert!(offer["sdp"].as_str().unwrap().contains("m=video"));

    ws.send(json!({"version":2,"type":"work-handoff","generation":generation}))
        .await;
    expect_browser_handoff(&mut ws, generation).await;

    // After the browser relinquishes, the paired publisher can resume the
    // preserved workstation generation.
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["phase"], "detached");
    let resumed = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            "",
            4,
            status["generation"].as_u64().unwrap(),
            status["revision"].as_u64().unwrap(),
            json!({"action":"resume"}),
        ),
    )
    .await;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
    assert_eq!(resumed.json()["result"], "ticket");
    assert_eq!(resumed.json()["ticket"]["role"], "control");
    let returned: wire::AttachmentTicket =
        serde_json::from_value(resumed.json()["ticket"].clone()).unwrap();
    assert!(returned.resume_binding.is_some() && returned.resume_binding != owner.resume_binding);
    server.abort();
}

#[tokio::test]
async fn paired_revocation_retires_active_browser_controller_and_returns_to_fresh_authorization() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let (_fail, _stub) = register_stub_with_tracked(&s, true, true);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;
    let code = issue_browser_code(&s, &owner, 2).await;
    let grant_token =
        exchange_browser_ok(&s, &code, "Revocable controller", "controller").await["grant_token"]
            .clone();
    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"controller","generation":owner.generation})).await;
    let authenticated = loop {
        let message = ws.next().await.unwrap();
        if message["type"] == "work-authenticated" {
            break message;
        }
    };
    assert_eq!(authenticated["generation"], owner.generation);

    // The original paired controller can still end the browser holder while
    // its exact paired authorization remains live.
    let revoked = post_json(
        &s,
        &s.connection,
        wire::BROWSER_PATH,
        request(&owner, 3, json!({"op":"revoke","token":code})),
    )
    .await;
    assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.text());
    // Authenticating changed the audience. Its notification may already
    // be queued when the paired device revokes access. No other traffic
    // is allowed and the server must still close the socket promptly.
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = ws.next().await {
            assert_eq!(message["type"], "audience-updated");
        }
    })
    .await
    .expect("browser controller socket closes on revocation");
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["phase"], "detached");
    // Old paired/native attachment was fenced; returning requires a fresh
    // resume and attachment token from the new holder authority.
    post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&owner, 4, json!({"op":"list"})),
    )
    .await
    .assert_error(409, "not_session_owner");
    let resumed = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            "",
            5,
            status["generation"].as_u64().unwrap(),
            status["revision"].as_u64().unwrap(),
            json!({"action":"resume"}),
        ),
    )
    .await;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
    let next: wire::AttachmentTicket =
        serde_json::from_value(resumed.json()["ticket"].clone()).unwrap();
    assert_ne!(next.attachment_token, owner.attachment_token);
    assert_eq!(next.role, wire::WorkRole::Control);
    server.abort();
}

#[tokio::test]
async fn browser_controller_approval_survives_paired_disconnect_before_authentication() {
    use butterpollo_webrtc::test_support::Ws;
    butterpollo_webrtc::sdp::testing::install_crypto();
    let s = Setup::with(VIEW_BIT);
    let (_fail, stub) = register_stub_with_tracked(&s, true, true);
    grant_owner_control(&s);
    let owner = start_ticket(&s).await;
    let code = issue_browser_code(&s, &owner, 2).await;
    // Approval/exchange happens while the paired publisher is still attached.
    let exchanged_json = exchange_browser_ok(&s, &code, "Deferred controller", "controller").await;
    assert_eq!(exchanged_json["generation"], owner.generation);
    let grant_token = exchanged_json["grant_token"].clone();
    let rev = status_revision(&s, &s.connection).await;
    let disconnected = disconnect_owner(&s, &owner, 3, rev).await;
    assert_eq!(disconnected.json()["result"], "ticket");

    let (addr, server) = spawn_guest_ws_server(&s).await;
    let mut ws = Ws::connect_with(addr, "/work/signal", GUEST_WS_HEADERS).await;
    ws.send(json!({"version":2,"type":"work-authenticate","grant_token":grant_token,"role":"controller","generation":owner.generation})).await;
    let authenticated = loop {
        let message = ws.next().await.unwrap();
        if message["type"] == "work-authenticated" {
            break message;
        }
    };
    let generation = authenticated["generation"].as_u64().unwrap();
    assert!(generation > owner.generation);
    assert!(
        stub.admitted
            .lock()
            .unwrap()
            .iter()
            .any(|(_, member_generation, role)| {
                *member_generation == generation && *role == host::Role::Control
            })
    );
    ws.send(json!({"version":2,"type":"work-handoff","generation":generation}))
        .await;
    expect_browser_handoff(&mut ws, generation).await;
    let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    assert_eq!(status["phase"], "detached");
    server.abort();
}
