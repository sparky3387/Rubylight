//! One verified workstation per host. Only explicit local registration
//! publishes the catalog, controller endpoint and dedicated TLS port.
use super::{
    approval, games, listener,
    recovery::RecoveryJournalV2,
    worker::{Action, Inventory, Resources, Services, Worker},
};
use crate::{network, state::Shared};
use ErrorCode::{
    InvalidRequest as Invalid, NotSessionOwner as Stale, PermissionRequired as Denied,
    RevisionConflict as Conflict, TemporarilyUnavailable as Unavailable,
};
use anyhow::{Result as AnyResult, ensure};
use butterpollo_session::workstation::setup::WorkstationProvisioning;
use butterpollo_session::{
    state::Client,
    workstation::{
        AccessPath, Attachment, AttachmentId, IsolationEvidence, LockPolicy, Phase, PresentationId,
        Role,
        access::{ControllerAccess, ViewerAccess, ViewerCandidate},
        catalog::Endpoint,
        child::{ChildDesktop, ChildProvider},
        native::{self, CallerGrant, Facts, MemberFacts, OpVerdict, SessionVerdict},
        provider::{
            Coordinator, CoordinatorError, CoordinatorPhase, DeviceSession, EndConfirmation,
            ProviderError, ProviderSession,
        },
    },
};
use butterpollo_win_io::workstation::{
    desktop::SignIn,
    supervisor::{ApprovedApplication, provisioned_desktop},
};
use rubylight_native_api::{error::ErrorCode, workstation as wire};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    net::{SocketAddr, TcpListener},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod browser;
mod console;
mod viewers;
pub use browser::BrowserCommand;
pub use console::Management;

pub(super) type Live<D> = Coordinator<ChildProvider<D, Worker>>;
type Reply = Result<Value, ErrorCode>;
type Serve<D> =
    fn(&Engine<D>, &Shared, Attachment, rubylight_wire::work_bind::transport::ServerTransport);
type StartBrowser<D> = fn(
    &Engine<D>,
    &mut Live<D>,
    &Attachment,
    Option<butterpollo_media_policy::workstation::UserChoices>,
) -> Result<(), ErrorCode>;
type LaunchApp<D> = fn(
    &mut Live<D>,
    &dyn Services,
    &Attachment,
    u64,
    &dyn Fn() -> bool,
) -> Result<(), CoordinatorError>;

struct Hooks<D: ChildDesktop> {
    serve: Serve<D>,
    start_browser: StartBrowser<D>,
    launch_app: LaunchApp<D>,
}

pub enum Request {
    Status,
    Session(wire::SessionRequest),
    Viewers(wire::ViewersRequest),
    Displays(wire::DisplaysRequest),
    Apps(wire::AppsRequest),
    Manage(wire::ManageRequest),
    Browser(wire::BrowserRequest),
    Files(wire::FilesRequest),
}

pub struct WorkstationRuntime {
    engine: Box<dyn Plane>,
    retired: std::sync::RwLock<bool>,
    listener: Mutex<Option<std::thread::JoinHandle<()>>>,
    pub(super) listening: Arc<AtomicBool>,
    pub(super) auth_epoch: Arc<AtomicU64>,
    pub(super) resources: Arc<Resources>,
    pub(super) port: u16,
    pub(super) changed: tokio::sync::watch::Sender<u64>,
    pub(super) management: Mutex<()>,
    pub(crate) admission: Mutex<()>,
}
pub(super) struct Engine<D: ChildDesktop> {
    pub live: Arc<Mutex<Live<D>>>,
    pub auth_epoch: Arc<AtomicU64>,
    pub resources: Arc<Resources>,
    book: Mutex<Book>,
    pub(super) publisher: Mutex<Option<listener::Publisher>>,
    serve: Serve<D>,
    start_browser: StartBrowser<D>,
    launch_app: LaunchApp<D>,
}

/// Transparently bumps `auth_epoch` whenever provider effects, teardown,
/// policy changes, or browser/controller revocations fire — including calls
/// routed through `Endpoint::invalidate` or `LocalControl::disconnect`.
struct EpochServices {
    inner: Arc<dyn Services>,
    auth_epoch: Arc<AtomicU64>,
}

impl EpochServices {
    fn bump(&self) {
        self.auth_epoch.fetch_add(1, Ordering::AcqRel);
    }
}

impl super::recovery::Recovery for EpochServices {
    fn restore_if_owned(
        &self,
        m: &super::recovery::Mutation,
    ) -> anyhow::Result<super::recovery::Outcome> {
        self.inner.restore_if_owned(m)
    }
}

impl Services for EpochServices {
    fn interrupt(&self) {
        self.bump();
        self.inner.interrupt();
    }
    fn capabilities(&self) -> wire::WorkstationCapabilities {
        self.inner.capabilities()
    }
    fn provisioned(&self) -> Option<(u64, WorkstationProvisioning)> {
        self.inner.provisioned()
    }
    fn change_policy(
        &self,
        revision: u64,
        policy: WorkstationProvisioning,
    ) -> super::worker::Result<()> {
        self.bump();
        self.inner.change_policy(revision, policy)
    }
    fn playback_available(&self) -> bool {
        self.inner.playback_available()
    }
    fn track_socket(&self, socket: std::sync::Weak<std::net::TcpStream>) -> bool {
        self.inner.track_socket(socket)
    }
    fn authorize_start(&self, grant: Option<Arc<dyn Fn() -> bool + Send + Sync>>) {
        self.inner.authorize_start(grant);
    }
    fn controller_admitted(&self, session: &ProviderSession, member: &Attachment) {
        self.bump();
        self.inner.controller_admitted(session, member);
    }
    fn security_keys(
        &self,
        session: &ProviderSession,
    ) -> Option<Arc<butterpollo_win_io::workstation::webauthn::Bridge>> {
        self.inner.security_keys(session)
    }
    fn approved(&self) -> Option<butterpollo_session::workstation::catalog::Approved> {
        self.inner.approved()
    }
    fn can_stream(&self, member: &Attachment, id: u64) -> bool {
        self.inner.can_stream(member, id)
    }
    fn presentation(&self) -> String {
        self.inner.presentation()
    }
    fn prepare_presentation(
        &self,
        member: &Attachment,
        scope: &str,
    ) -> super::worker::Result<super::worker::PreparedPresentation> {
        self.inner.prepare_presentation(member, scope)
    }
    fn commit_presentation(&self, prepared: super::worker::PreparedPresentation) {
        self.bump();
        self.inner.commit_presentation(prepared);
    }
    fn observe(&self, session: &ProviderSession) -> super::worker::Result<IsolationEvidence> {
        let result = self.inner.observe(session);
        if result.is_err() {
            self.bump();
        }
        result
    }
    fn first_frame(
        &self,
        session: &ProviderSession,
        presentation: PresentationId,
    ) -> super::worker::Result<butterpollo_session::workstation::provider::ProviderFrame> {
        self.inner.first_frame(session, presentation)
    }
    fn effects(
        &self,
        generation: u64,
        effects: butterpollo_session::workstation::Effects,
    ) -> super::worker::Result<()> {
        self.bump();
        self.inner.effects(generation, effects)
    }
    fn shutdown(&self, generation: u64) -> super::worker::Result<()> {
        self.bump();
        self.inner.shutdown(generation)
    }
    fn inventory(&self, session: &ProviderSession) -> super::worker::Result<Inventory> {
        self.inner.inventory(session)
    }
    fn plan(
        &self,
        generation: u64,
        action: &Action,
    ) -> super::worker::Result<Vec<super::recovery::Mutation>> {
        self.inner.plan(generation, action)
    }
    fn execute(
        &self,
        session: &ProviderSession,
        action: &Action,
        authorized: &dyn Fn() -> bool,
    ) -> super::worker::Result<()> {
        self.inner.execute(session, action, authorized)
    }
    fn windows(
        &self,
        publisher: &Attachment,
        member: &Attachment,
    ) -> super::worker::Result<Vec<butterpollo_session::workstation::supervisor::Application>> {
        self.inner.windows(publisher, member)
    }
    #[cfg(any(test, feature = "test-support"))]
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
        self.inner.test_window(app_id)
    }
    fn emit(
        &self,
        member: &Attachment,
        track: (u64, u64),
        packets: &[Vec<u8>],
        send: &mut dyn FnMut(&[u8]) -> bool,
    ) -> bool {
        self.inner.emit(member, track, packets, send)
    }
    fn audio(
        &self,
        route: &butterpollo_session::workstation::provider::audio::Route,
    ) -> super::worker::Result<
        Option<Box<dyn butterpollo_session::workstation::provider::audio::AudioPort>>,
    > {
        self.inner.audio(route)
    }
    fn revision(
        &self,
        s: &ProviderSession,
    ) -> super::worker::Result<butterpollo_session::workstation::provider::clipboard::Revision>
    {
        self.inner.revision(s)
    }
    fn clipboard_status(
        &self,
        member: &Attachment,
    ) -> Option<(
        butterpollo_session::workstation::provider::clipboard::Revision,
        Option<butterpollo_session::workstation::provider::clipboard::Format>,
    )> {
        self.inner.clipboard_status(member)
    }
    fn copy(
        &self,
        s: &ProviderSession,
        revision: butterpollo_session::workstation::provider::clipboard::Revision,
        format: butterpollo_session::workstation::provider::clipboard::Format,
        allowed: &dyn Fn() -> bool,
    ) -> super::worker::Result<
        std::result::Result<
            butterpollo_session::workstation::provider::clipboard::Item,
            butterpollo_session::workstation::provider::clipboard::Error,
        >,
    > {
        self.inner.copy(s, revision, format, allowed)
    }
    fn paste(
        &self,
        s: &ProviderSession,
        revision: butterpollo_session::workstation::provider::clipboard::Revision,
        item: butterpollo_session::workstation::provider::clipboard::Item,
        allowed: &dyn Fn() -> bool,
    ) -> super::worker::Result<
        std::result::Result<
            butterpollo_session::workstation::provider::clipboard::Revision,
            butterpollo_session::workstation::provider::clipboard::Error,
        >,
    > {
        self.inner.paste(s, revision, item, allowed)
    }
    fn expire_files(&self) {
        self.inner.expire_files();
    }
    fn stage_stat(
        &self,
        member: &Attachment,
        share: u64,
        entry: u64,
    ) -> super::worker::Result<
        Option<butterpollo_session::workstation::transfer::storage::PinnedSource>,
    > {
        self.inner.stage_stat(member, share, entry)
    }
    fn stage_clipboard<'a>(
        &'a self,
        member: &'a Attachment,
        revision: butterpollo_session::workstation::provider::clipboard::Revision,
    ) -> super::worker::Result<super::worker::FileCompletion<'a>> {
        self.inner.stage_clipboard(member, revision)
    }
    fn browse(
        &self,
        member: &Attachment,
        request: &wire::FilesRequest,
        pin: Option<butterpollo_session::workstation::transfer::storage::PinnedSource>,
        revision: u64,
        allowed: &dyn Fn() -> bool,
    ) -> super::worker::Result<wire::FilesReply> {
        self.inner.browse(member, request, pin, revision, allowed)
    }
    fn file(
        &self,
        member: &Attachment,
        offer: Option<butterpollo_session::workstation::transfer::service::Offer>,
        kind: u8,
        download: bool,
    ) -> Option<super::worker::FileRequest> {
        self.inner.file(member, offer, kind, download)
    }
    fn file_bound(
        &self,
        member: &Attachment,
        prior: Option<butterpollo_session::workstation::transfer::service::Link>,
        link: butterpollo_session::workstation::transfer::service::Link,
        lifetime: butterpollo_session::workstation::transfer::service::FileLifetime,
    ) -> super::worker::Result<()> {
        self.inner.file_bound(member, prior, link, lifetime)
    }
    fn file_cancelled(
        &self,
        member: &Attachment,
        link: butterpollo_session::workstation::transfer::service::Link,
    ) -> super::worker::Result<()> {
        self.inner.file_cancelled(member, link)
    }
    fn downloaded(
        &self,
        member: &Attachment,
        link: butterpollo_session::workstation::transfer::service::Link,
    ) -> super::worker::Result<()> {
        self.inner.downloaded(member, link)
    }
    fn stage_upload<'a>(
        &'a self,
        member: &'a Attachment,
        link: butterpollo_session::workstation::transfer::service::Link,
        file: std::fs::File,
    ) -> super::worker::Result<super::worker::FileCompletion<'a>> {
        self.inner.stage_upload(member, link, file)
    }
    fn committed(&self, member: &Attachment, file: std::fs::File) -> super::worker::Result<()> {
        self.inner.committed(member, file)
    }
    fn approve_browser(&self, m: &Attachment, visit: u64) -> bool {
        self.inner.approve_browser(m, visit)
    }
    fn rebind_browser_control(&self, old: &Attachment, new: &Attachment, visit: u64) -> bool {
        self.bump();
        self.inner.rebind_browser_control(old, new, visit)
    }
    fn browser_viewer_attach(&self, issuer: &Attachment, member: &Attachment) {
        self.inner.browser_viewer_attach(issuer, member);
    }
    fn browser_viewer_detach(&self, member: &Attachment) {
        self.bump();
        self.inner.browser_viewer_detach(member);
    }
    fn browser_viewer_member(&self, issuer: &Attachment) -> Option<Attachment> {
        self.inner.browser_viewer_member(issuer)
    }
    fn browser_video_app(&self) -> Option<u64> {
        self.inner.browser_video_app()
    }
    fn browser_source(
        &self,
        owner: &Attachment,
        viewer: Option<&Attachment>,
    ) -> super::worker::Result<butterpollo_session::workstation::supervisor::Application> {
        self.inner.browser_source(owner, viewer)
    }
    fn browser_video(
        &self,
        member: &Attachment,
        app: u64,
        picture: &butterpollo_session::workstation::presentation::bridge::AccessUnit,
    ) -> bool {
        self.inner.browser_video(member, app, picture)
    }
    fn browser_alive(&self, visit: u64) -> bool {
        self.inner.browser_alive(visit)
    }
    fn browser_pending(&self, member: &Attachment) -> bool {
        self.inner.browser_pending(member)
    }
    fn browser_pending_visits(&self, member: &Attachment) -> Vec<u64> {
        self.inner.browser_pending_visits(member)
    }
    fn browser_driver_claim(&self, owner: &Attachment) -> super::worker::BrowserDriverClaim {
        self.inner.browser_driver_claim(owner)
    }
    fn browser_driver_release(&self, owner: &Attachment, token: u64) {
        self.inner.browser_driver_release(owner, token);
    }
    fn browser_driver_request_stop(&self, owner: &Attachment, token: u64) -> bool {
        self.inner.browser_driver_request_stop(owner, token)
    }
    fn browser_driver_active(&self, owner: &Attachment) -> bool {
        self.inner.browser_driver_active(owner)
    }
    fn browser_driver_stop_requested(&self, owner: &Attachment, token: u64) -> bool {
        self.inner.browser_driver_stop_requested(owner, token)
    }
    fn browser_driver_finish(&self, owner: &Attachment, token: u64) -> bool {
        self.inner.browser_driver_finish(owner, token)
    }
    fn browser_publisher_begin(&self, owner: &Attachment) -> bool {
        self.inner.browser_publisher_begin(owner)
    }
    fn publisher_pinned(&self, owner: &Attachment, ids: &[u64]) {
        self.inner.publisher_pinned(owner, ids);
    }
    fn browser_publisher_end(&self, owner: &Attachment) {
        self.inner.browser_publisher_end(owner);
    }
    fn browser_publisher_handoff(&self, owner: &Attachment) -> Option<u64> {
        self.inner.browser_publisher_handoff(owner)
    }
    fn close_browser_member(&self, owner: &Attachment) {
        self.bump();
        self.inner.close_browser_member(owner);
    }
    fn browser_control(&self, member: &Attachment, visit: u64) -> bool {
        self.inner.browser_control(member, visit)
    }
    fn signal(
        self: Arc<Self>,
        member: &Attachment,
        visit: u64,
        control: bool,
        current: Arc<dyn Fn() -> bool + Send + Sync>,
        message: &Value,
        activity: Arc<dyn Fn() + Send + Sync>,
    ) -> super::worker::Result<Option<Value>> {
        self.inner
            .clone()
            .signal(member, visit, control, current, message, activity)
    }
    fn close_browser(&self, visit: u64) {
        self.bump();
        self.inner.close_browser(visit);
    }
    fn games(&self) -> Option<&dyn super::games::PrivateGames> {
        self.inner.games()
    }
}
trait Plane: Send + Sync {
    fn game_available(&self) -> bool;
    fn is_idle(&self) -> bool;
    fn update_policy(
        &self,
        h: &Shared,
        revision: u64,
        policy: WorkstationProvisioning,
    ) -> AnyResult<()>;
    fn retry_cleanup(&self) -> AnyResult<()>;
    fn request(
        &self,
        h: &Shared,
        client: &Client,
        path: AccessPath,
        r: Request,
        cancel: &AtomicBool,
    ) -> Reply;
    fn management(&self, h: &Shared, op: Management) -> Reply;
    fn browser(&self, h: &Shared, cmd: BrowserCommand) -> Reply;
    fn accept(&self, h: &Shared, client: Client, path: AccessPath, stream: listener::Stream);
    fn tick(&self, h: &Shared);
}
pub fn access_path(peer: SocketAddr) -> AccessPath {
    match network::peer_reach(peer) {
        network::Reach::Wan => AccessPath::Wan,
        _ => AccessPath::Lan,
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn token() -> String {
    hex::encode(butterpollo_crypto::crypto::random::<32>())
}
fn device(c: &Client) -> DeviceSession {
    DeviceSession::new(&c.uuid, true, true)
}
fn control(h: &Shared, c: &Client, path: AccessPath) -> Option<ControllerAccess> {
    h.work_access
        .control_evidence(&h.paired.read().ok()?.clients, c, path)
}
fn viewer(h: &Shared, c: &Client, path: AccessPath) -> Option<ViewerAccess> {
    h.work_access
        .viewer_evidence(&h.paired.read().ok()?.clients, c, path)
}
fn grant(h: &Shared, c: &Client, path: AccessPath) -> Option<CallerGrant> {
    control(h, c, path)
        .map(|a| CallerGrant::control(&a))
        .or_else(|| viewer(h, c, path).map(|a| CallerGrant::viewer(&a)))
}
fn error(e: CoordinatorError) -> ErrorCode {
    match e {
        CoordinatorError::Busy => ErrorCode::SessionBusy,
        CoordinatorError::StaleGeneration | CoordinatorError::StaleAttempt => Conflict,
        CoordinatorError::NotAuthenticated
        | CoordinatorError::ConfirmationRequired
        | CoordinatorError::NotSignedIn
        | CoordinatorError::Policy(_) => Denied,
        _ => Unavailable,
    }
}
pub(super) fn runtime(h: &Shared) -> Arc<WorkstationRuntime> {
    h.work_runtime.get().expect("registered engine")
}
impl WorkstationRuntime {
    /// No default or discovery-based entry point. The caller owns binding
    /// the dedicated socket, provisioned images and independently measured
    /// evidence. The installed host calls this only after a successful live measurement.
    pub fn register(
        h: &Shared,
        evidence: &IsolationEvidence,
        services: Arc<super::services::WindowsServices>,
        socket: TcpListener,
        sign_in: SignIn,
        apps: Vec<ApprovedApplication>,
    ) -> AnyResult<()> {
        let desktop = provisioned_desktop(
            sign_in,
            apps,
            services.worker.clone(),
            services.playback,
            services.microphone,
        )?;
        Self::install(
            h,
            evidence,
            services,
            socket,
            desktop,
            Hooks {
                serve: listener::supervised,
                start_browser: listener::start_browser,
                launch_app: |live, _, owner, app, allowed| {
                    live.launch_approved_application(owner, app, allowed)
                },
            },
        )
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn register_test<D: ChildDesktop + Send + 'static>(
        h: &Shared,
        evidence: &IsolationEvidence,
        services: Arc<dyn Services>,
        socket: TcpListener,
        desktop: D,
    ) -> AnyResult<()> {
        ensure!(socket.local_addr()?.ip().is_loopback());
        Self::install(
            h,
            evidence,
            services,
            socket,
            desktop,
            Hooks {
                serve: listener::fixture::connect,
                start_browser: listener::fixture::start,
                launch_app: |live, services, owner, app_id, allowed| {
                    let session = live
                        .owned_session()
                        .ok_or(CoordinatorError::NotAuthenticated)?;
                    if owner.role != Role::Control || !allowed() {
                        return Err(CoordinatorError::NotAuthenticated);
                    }
                    services
                        .execute(
                            session,
                            &Action::Apps(wire::AppsOperation::Launch { app_id }),
                            allowed,
                        )
                        .map_err(CoordinatorError::Provider)
                },
            },
        )
    }
    fn install<D: ChildDesktop + Send + 'static>(
        h: &Shared,
        evidence: &IsolationEvidence,
        services: Arc<dyn Services>,
        socket: TcpListener,
        desktop: D,
        hooks: Hooks<D>,
    ) -> AnyResult<()> {
        let Hooks {
            serve,
            start_browser,
            launch_app,
        } = hooks;
        static INSTALL: Mutex<()> = Mutex::new(());
        let _guard = INSTALL
            .lock()
            .map_err(|_| anyhow::anyhow!("registration unavailable"))?;
        ensure!(
            h.work_runtime.get().is_none()
                && h.workspaces.get().is_none()
                && h.background_games.get().is_none(),
            "Work already registered"
        );
        let verified = evidence
            .verify()
            .map_err(|_| anyhow::anyhow!("incomplete Work isolation evidence"))?;
        let port = socket.local_addr()?.port();
        let auth_epoch = Arc::new(AtomicU64::new(0));
        let services: Arc<dyn Services> = Arc::new(EpochServices {
            inner: services,
            auth_epoch: auth_epoch.clone(),
        });
        let resources = Arc::new(Resources {
            services: services.clone(),
            journal: Mutex::new(RecoveryJournalV2::open(&h.directory)?),
        });
        resources
            .recover()
            .map_err(|_| anyhow::anyhow!("Work recovery needs local repair"))?;
        let live = Arc::new(Mutex::new(Coordinator::new(ChildProvider::new(
            desktop,
            Worker::new(resources.clone(), verified),
        ))));
        {
            let mut session = live
                .lock()
                .map_err(|_| anyhow::anyhow!("Work unavailable"))?;
            if let Some((revision, policy)) = services.provisioned() {
                session.set_share_policy(revision, policy)?;
            }
            session.set_desktop_presentation_verified(services.capabilities().desktop_presentation);
        }
        let games = services.games().is_some();
        let endpoint =
            Endpoint::for_provider(&h.directory, live.clone(), move || services.approved());
        let engine = Engine {
            live,
            auth_epoch: auth_epoch.clone(),
            resources: resources.clone(),
            book: Mutex::new(Book::load(h)?),
            publisher: Mutex::default(),
            serve,
            start_browser,
            launch_app,
        };
        let instance = Arc::new(Self {
            engine: Box::new(engine),
            retired: std::sync::RwLock::new(false),
            listener: Mutex::default(),
            listening: Arc::new(AtomicBool::new(true)),
            auth_epoch,
            resources,
            port,
            changed: tokio::sync::watch::channel(0).0,
            management: Mutex::new(()),
            admission: Mutex::new(()),
        });
        let (start, handle) = listener::prepare(h, socket, &instance)?;
        *instance.listener.lock().unwrap() = Some(handle);
        h.workspaces
            .set(endpoint)
            .map_err(|_| anyhow::anyhow!("Work catalog busy"))?;
        if games {
            h.background_games
                .set(Arc::new(games::Registered(Arc::downgrade(h)))
                    as Arc<dyn games::BackgroundGames>)
                .map_err(|_| anyhow::anyhow!("Work games busy"))?;
        }
        h.work_runtime
            .set(instance)
            .map_err(|_| anyhow::anyhow!("Work runtime busy"))?;
        start
            .send(())
            .map_err(|_| anyhow::anyhow!("Work listener unavailable"))?;
        h.maintain_wake().notify_one();
        Ok(())
    }
    fn enter(&self) -> Result<std::sync::RwLockReadGuard<'_, bool>, ErrorCode> {
        let gate = self.retired.read().map_err(|_| Unavailable)?;
        if *gate {
            return Err(Unavailable);
        }
        Ok(gate)
    }
    pub(super) fn retire(&self, h: &Shared) -> AnyResult<()> {
        {
            let mut gate = self
                .retired
                .try_write()
                .map_err(|_| anyhow::anyhow!("Work is busy"))?;
            let _admission = self
                .admission
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Work is starting"))?;
            ensure!(
                !*gate && self.engine.game_available(),
                "End Work before changing the provider"
            );
            self.resources
                .recover()
                .map_err(|_| anyhow::anyhow!("Work recovery is pending"))?;
            *gate = true;
            self.listening.store(false, Ordering::Release);
            self.interrupt();
            self.notify();
            h.background_games.take();
            h.work_runtime.take();
            h.workspaces.take();
        }
        if let Some(handle) = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("Work listener failed"))?;
        }
        h.maintain_wake().notify_one();
        Ok(())
    }
    pub(super) fn update_policy(
        &self,
        h: &Shared,
        revision: u64,
        policy: WorkstationProvisioning,
    ) -> AnyResult<()> {
        let _gate = self
            .enter()
            .map_err(|_| anyhow::anyhow!("retired Work runtime"))?;
        self.engine.update_policy(h, revision, policy)
    }
    pub(crate) fn retry_cleanup(&self) -> AnyResult<()> {
        self.engine.retry_cleanup()
    }
    pub fn capabilities(&self) -> wire::WorkstationCapabilities {
        self.resources.services.capabilities()
    }
    pub fn request(
        &self,
        h: &Shared,
        client: &Client,
        path: AccessPath,
        request: Request,
        cancel: &AtomicBool,
    ) -> Reply {
        let _gate = self.enter()?;
        self.engine.request(h, client, path, request, cancel)
    }
    pub fn management(&self, h: &Shared, op: Management) -> Reply {
        let _gate = self.enter()?;
        self.engine.management(h, op)
    }
    pub fn browser(&self, h: &Shared, cmd: BrowserCommand) -> Reply {
        let _gate = self.enter()?;
        self.engine.browser(h, cmd)
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }
    pub(super) fn game_available(&self) -> bool {
        self.engine.game_available()
    }
    /// Whether this workstation runtime has any active, starting, detached,
    /// blocked, or pending-cleanup session (or an active admission/retirement).
    pub fn is_busy(&self) -> bool {
        self.admission.try_lock().is_err() || self.is_busy_with_admission_held()
    }
    pub(crate) fn is_busy_with_admission_held(&self) -> bool {
        self.retired.try_read().is_err() || !self.engine.is_idle()
    }
    pub fn interrupt(&self) {
        self.auth_epoch.fetch_add(1, Ordering::AcqRel);
        self.resources.services.interrupt()
    }
    pub fn notify(&self) {
        self.auth_epoch.fetch_add(1, Ordering::AcqRel);
        self.changed.send_modify(|v| *v = v.wrapping_add(1))
    }
    pub(super) fn accept(
        &self,
        h: &Shared,
        client: Client,
        path: AccessPath,
        stream: listener::Stream,
    ) {
        let Ok(_gate) = self.enter() else { return };
        let Ok(connection) = stream.sock.try_clone().map(Arc::new) else {
            return;
        };
        if !self
            .resources
            .services
            .track_socket(Arc::downgrade(&connection))
        {
            return;
        }
        self.engine.accept(h, client, path, stream);
        drop(connection);
    }
    pub(super) fn tick(&self, h: &Shared) {
        let Ok(_gate) = self.enter() else { return };
        self.engine.tick(h)
    }
}

struct Visit {
    member: Attachment,
    client: Client,
    key: String,
    visit: u64,
    since: u64,
    deadline: Instant,
    connected: bool,
    fenced: bool,
    last_active: Instant,
}
struct Receipt {
    device: String,
    path: AccessPath,
    id: u64,
    fingerprint: [u8; 32],
    reply: Value,
    attachment: AttachmentId,
}
#[derive(Default)]
struct Book {
    revision: u64,
    visits: Vec<Visit>,
    next_visit: u64,
    invitations: Vec<(AttachmentId, ViewerCandidate, Instant)>,
    grants: Vec<browser::Grant>,
    viewer_members: Vec<(Attachment, Attachment)>,
    receipts: VecDeque<Receipt>,
    preferences: console::Preferences,
    idle_timer: console::IdleTimer,
}
impl Book {
    fn publisher(&self, member: &Attachment) -> Option<&Attachment> {
        self.visits
            .iter()
            .find(|v| {
                !v.fenced
                    && v.member.role == Role::Control
                    && v.member.presentation == member.presentation
                    && v.member.generation == member.generation
            })
            .map(|v| &v.member)
            .or_else(|| self.browser_publisher(member))
    }

    fn number(&mut self) -> u64 {
        self.next_visit += 1;
        self.next_visit
    }
    fn update(&mut self, h: &Shared) {
        self.revision += 1;
        runtime(h).notify()
    }
    fn prune<D: ChildDesktop>(&mut self, h: &Shared, live: &mut Live<D>) {
        let before = self.visits.len();
        let control = self.browser_controls();
        self.visits.retain(|v| {
            if v.fenced {
                control && v.deadline > Instant::now()
            } else {
                live.workstation()
                    .is_some_and(|s| s.validate_attachment(&v.member).is_ok())
            }
        });
        self.invitations.retain(|(id, candidate, until)| {
            *until > Instant::now()
                && candidate.current()
                && self.visits.iter().any(|v| !v.fenced && v.member.id == *id)
        });
        self.receipts
            .retain(|r| self.visits.iter().any(|v| v.member.id == r.attachment));
        self.expire_grants_live(h, live);
        let control = self.browser_controls();
        if self
            .visits
            .iter()
            .any(|v| v.fenced && (!control || v.deadline <= Instant::now()))
        {
            self.visits
                .retain(|v| !v.fenced || (control && v.deadline > Instant::now()));
            self.invitations.retain(|(id, _, until)| {
                *until > Instant::now() && self.visits.iter().any(|v| v.member.id == *id)
            });
            self.receipts
                .retain(|r| self.visits.iter().any(|v| v.member.id == r.attachment));
        }
        if self.visits.len() != before {
            self.update(h)
        }
    }
    fn facts<D: ChildDesktop>(
        &self,
        live: &Live<D>,
        c: &Client,
        path: AccessPath,
        i: &Inventory,
        blocked: bool,
        provider_ready: bool,
    ) -> Facts {
        let visit = self.visits.iter().find(|v| {
            !v.fenced
                && v.member.device == c.uuid
                && v.member.path == path
                && v.client.cert == c.cert
        });
        let phase = if blocked {
            Phase::Blocked
        } else {
            live.workstation().map_or(Phase::Ended, |s| s.phase())
        };
        Facts {
            phase,
            generation: live.workstation().map_or(0, |s| s.generation()),
            revision: self.revision,
            provider_ready,
            attached: visit.is_some(),
            caller_is_controller: visit.is_some_and(|v| v.member.role == Role::Control),
            has_controller: live.workstation().is_some_and(|s| s.owner().is_some()),
            displays: i.displays.len() as u32,
            apps: i.apps.len() as u32,
            peripherals_attached: i.peripherals.iter().filter(|p| p.attached).count() as u32,
            telemetry: i.telemetry,
        }
    }
    fn verify(
        &mut self,
        c: &Client,
        path: AccessPath,
        token: &str,
        generation: u64,
    ) -> Result<Attachment, ErrorCode> {
        let v = self
            .visits
            .iter_mut()
            .find(|v| {
                v.member.device == c.uuid
                    && v.member.path == path
                    && v.member.generation == generation
                    && v.client.cert == c.cert
                    && butterpollo_crypto::crypto::equal(
                        v.member.workspace_token().as_bytes(),
                        token.as_bytes(),
                    )
            })
            .ok_or(Stale)?;
        if !v.connected && v.deadline <= Instant::now() {
            return Err(Stale);
        }
        if v.fenced {
            return Err(Stale);
        }
        v.last_active = Instant::now();
        Ok(v.member.clone())
    }
}
fn role(m: &Attachment) -> wire::WorkRole {
    if m.role == Role::Control {
        wire::WorkRole::Control
    } else {
        wire::WorkRole::Viewer
    }
}
fn ticket<D: ChildDesktop>(
    h: &Shared,
    live: &Live<D>,
    m: &Attachment,
    id: u64,
    scope: &str,
) -> Value {
    let mut ticket = native::ticket(
        m.workspace_token(),
        m.generation,
        role(m),
        scope.into(),
        runtime(h).port,
    );
    if scope != "released" {
        ticket.resume_binding = live.workstation().and_then(|w| w.resume_binding(m));
    }
    json!(wire::SessionReply::Ticket {
        request_id: id,
        ticket,
    })
}
fn refused(id: u64, reason: wire::RefusalReason, message: &str) -> Value {
    json!(wire::SessionReply::Refused {
        request_id: id,
        reason,
        message: message.into()
    })
}
impl<D: ChildDesktop + Send + 'static> Plane for Engine<D> {
    fn update_policy(
        &self,
        h: &Shared,
        revision: u64,
        policy: WorkstationProvisioning,
    ) -> AnyResult<()> {
        let mut live = self
            .live
            .lock()
            .map_err(|_| anyhow::anyhow!("Work unavailable"))?;
        live.set_share_policy(revision, policy.clone())?;
        self.bump_auth_epoch();
        self.resources
            .services
            .change_policy(revision, policy)
            .map_err(|_| anyhow::anyhow!("Work share policy unavailable"))?;
        let mut book = self
            .book
            .lock()
            .map_err(|_| anyhow::anyhow!("Work unavailable"))?;
        book.receipts.clear();
        book.update(h);
        Ok(())
    }
    fn retry_cleanup(&self) -> AnyResult<()> {
        let result = self
            .live
            .lock()
            .map_err(|_| anyhow::anyhow!("Work unavailable"))?
            .retry_cleanup()
            .map_err(|_| anyhow::anyhow!("Work cleanup pending"));
        self.bump_auth_epoch();
        result
    }
    fn game_available(&self) -> bool {
        self.live.try_lock().is_ok_and(|live| {
            matches!(
                live.phase(),
                CoordinatorPhase::Idle | CoordinatorPhase::Ended
            ) && !live.has_pending_cleanup()
        })
    }
    fn is_idle(&self) -> bool {
        let journal_clean = self
            .resources
            .journal
            .try_lock()
            .is_ok_and(|journal| journal.checkpoint() == 0);
        journal_clean
            && self.live.try_lock().is_ok_and(|live| {
                matches!(
                    live.phase(),
                    CoordinatorPhase::Idle | CoordinatorPhase::Ended
                ) && !live.has_pending_cleanup()
                    && !live.admission_pending()
                    && live.owned_session().is_none()
                    && live
                        .workstation()
                        .is_none_or(|ws| ws.phase() == Phase::Ended)
            })
    }
    fn request(
        &self,
        h: &Shared,
        c: &Client,
        path: AccessPath,
        r: Request,
        cancel: &AtomicBool,
    ) -> Reply {
        let mut live = self.live.lock().map_err(|_| Unavailable)?;
        live.expire_start();
        let mut grant = grant(h, c, path).ok_or(Denied)?;
        if matches!(
            live.phase(),
            CoordinatorPhase::Active | CoordinatorPhase::Detached
        ) {
            let _ = live.recheck_isolation();
        }
        let mut book = self.book.lock().map_err(|_| Unavailable)?;
        book.prune(h, &mut live);
        let inventory = self.inventory(&live)?;
        let (blocked, provider_ready) = status_readiness(&live, &self.resources.journal);
        let facts = book.facts(&live, c, path, &inventory, blocked, provider_ready);
        if facts.attached && !facts.caller_is_controller {
            grant = CallerGrant::viewer(&viewer(h, c, path).ok_or(Denied)?);
        }
        if matches!(r, Request::Status) {
            let mut members = book
                .visits
                .iter()
                .filter(|v| !v.fenced)
                .map(|v| MemberFacts {
                    role: role(&v.member),
                    device: v.client.name.clone(),
                    since_unix_ms: v.since,
                })
                .collect::<Vec<_>>();
            members.extend(book.connected_browser_member_facts());
            let mut status = native::status(&grant, &facts, &members);
            // A listener alone cannot establish that a connected physical
            // key is isolated. Keep discovery off pending that hardware gate.
            status.capabilities = self.resources.services.capabilities();
            return Ok(json!(status));
        }
        // A superseded paired controller can still withdraw its own invitation
        // briefly. That proof never counts as a live attachment for any other
        // operation, including replay of an old session receipt.
        if let Some(issuer) = book.visits.iter().find(|v| {
            v.fenced
                && v.member.device == c.uuid
                && v.member.path == path
                && v.client.cert == c.cert
        }) {
            let Request::Browser(req) = r else {
                return Err(ErrorCode::SessionBusy);
            };
            if !matches!(req.operation, wire::BrowserOperation::Revoke { .. }) {
                return Err(ErrorCode::SessionBusy);
            }
            req.validate().map_err(|_| Invalid)?;
            if !book.browser_controls()
                || !grant.can_control()
                || !authorized(h, issuer)
                || issuer.deadline <= Instant::now()
                || issuer.member.generation != req.generation
                || !butterpollo_crypto::crypto::equal(
                    issuer.member.workspace_token().as_bytes(),
                    req.attachment.as_bytes(),
                )
            {
                return Err(Stale);
            }
            let origin = issuer.member.clone();
            return book.browser_grant(h, origin, req, &mut live);
        }
        // Check the fresh attachment and directional grants before even
        // returning an idempotent reply containing filenames or metadata.
        if let Request::Files(req) = &r {
            req.validate().map_err(|_| Invalid)?;
            if matches!(
                native::decide_files(req, &grant, &facts),
                OpVerdict::Refused(_)
            ) {
                return Err(Denied);
            }
            book.verify(c, path, &req.attachment, req.generation)?;
        }
        let (id, fp) = r.identity();
        if let Some(old) = book
            .receipts
            .iter()
            .find(|r| r.id == id && r.device == c.uuid && r.path == path)
        {
            return if old.fingerprint == fp {
                Ok(old.reply.clone())
            } else {
                Err(Conflict)
            };
        }
        let reply = match r {
            Request::Session(req) => {
                match native::decide_session(&req, &grant, &facts) {
                    SessionVerdict::Refused(e) => {
                        return match e.reason {
                            wire::RefusalReason::InvalidRequest => Err(Invalid),
                            wire::RefusalReason::NotPermitted if !grant.can_control() => {
                                Err(Denied)
                            }
                            _ => Ok(refused(id, e.reason, &e.message)),
                        };
                    }
                    SessionVerdict::Approved { .. } => {}
                }
                use wire::SessionAction::*;
                match req.action {
                    Start {} | Resume {} | Watch {} | Handoff {}
                        if !matches!(req.action, Handoff {}) || !facts.attached =>
                    {
                        if !req.attachment.is_empty() {
                            return Err(Invalid);
                        }
                        // Continue here reserves the same admission path as
                        // resume, with the current controller pinned for release.
                        let handoff = matches!(req.action, Handoff {});
                        if handoff && book.browser_controls() {
                            return Err(ErrorCode::SessionBusy);
                        }
                        let watch = matches!(req.action, Watch {});
                        let fresh = matches!(
                            live.phase(),
                            CoordinatorPhase::Idle | CoordinatorPhase::Ended
                        );
                        // Serialize reservation with game launch and automatic updates,
                        // but never hold either gate while waiting for local approval.
                        if crate::updater::installing(h) {
                            return Err(Unavailable);
                        }
                        let registered = runtime(h);
                        let admission = registered
                            .admission
                            .try_lock()
                            .map_err(|_| ErrorCode::SessionBusy)?;
                        let transition = h
                            .launch_transition
                            .try_lock()
                            .map_err(|_| ErrorCode::SessionBusy)?;
                        if crate::updater::installing(h) {
                            return Err(Unavailable);
                        }
                        if self
                            .resources
                            .services
                            .games()
                            .is_some_and(|games| games.busy())
                        {
                            return Err(ErrorCode::SessionBusy);
                        }
                        let (attempt, key) = if watch {
                            let a = viewer(h, c, path).ok_or(Denied)?;
                            let key = a.device_key().to_string();
                            let owner = book
                                .visits
                                .iter()
                                .find(|v| !v.fenced && v.member.role == Role::Control)
                                // Watch has no attachment to expire. Without
                                // a live paired issuer it lacks permission.
                                .ok_or(Denied)?
                                .member
                                .clone();
                            let index = book
                                .invitations
                                .iter()
                                .position(|(id, candidate, until)| {
                                    *id == owner.id
                                        && *until > Instant::now()
                                        && candidate.matches(&a)
                                })
                                .ok_or(Denied)?;
                            book.invitations.remove(index);
                            (live.begin_paired_viewer(&owner, device(c), a), key)
                        } else {
                            let a = control(h, c, path).ok_or(Denied)?;
                            let key = a.device_key().to_string();
                            let attempt = if handoff
                                && let Some(owner) = live.workstation().and_then(|s| {
                                    s.attachments().find(|a| a.role == Role::Control).cloned()
                                }) {
                                live.begin_paired_handoff(&owner, device(c), a, owner.presentation)
                            } else if fresh {
                                live.begin_paired_start(
                                    device(c),
                                    a,
                                    PresentationId::new(),
                                    book.preferences.lock_policy(),
                                )
                            } else {
                                // Viewers can keep a session active without an owner.
                                // Continue here then needs ordinary resume admission,
                                // including the original scope for the same grant.
                                let presentation = live
                                    .previous_presentation(&a)
                                    .map(|(_, p)| p)
                                    .or_else(|| live.workstation()?.shared_presentation())
                                    .unwrap_or_default();
                                live.begin_paired_resume(device(c), a, presentation)
                            };
                            (attempt, key)
                        };
                        let attempt = attempt.map_err(error)?;
                        drop(transition);
                        drop(admission);
                        let prompt = approval::prompt(h, &mut live, attempt).map_err(error)?;
                        drop(book);
                        drop(live);
                        let answer = if let Some(mut pending) = prompt {
                            loop {
                                let mut locked = self.live.lock().map_err(|_| Unavailable)?;
                                if cancel.load(Ordering::Acquire) || h.stop.load(Ordering::Acquire)
                                {
                                    let _ = locked.cancel_start(attempt);
                                    return Err(Denied);
                                }
                                if let Poll::Ready(result) = pending.poll(&mut locked) {
                                    break Some(result.map_err(error)?);
                                }
                                drop(locked);
                                butterpollo_win_graphics::timing::wait(Duration::from_millis(10));
                            }
                        } else {
                            None
                        };
                        live = self.live.lock().map_err(|_| Unavailable)?;
                        book = self.book.lock().map_err(|_| Unavailable)?;
                        let current = || {
                            !cancel.load(Ordering::Acquire)
                                && !h.stop.load(Ordering::Acquire)
                                && !h.work_access.disconnect_pending()
                        };
                        if !current() || (handoff && book.browser_controls()) {
                            let _ = live.cancel_start(attempt);
                            return Err(Denied);
                        }
                        if fresh {
                            let prepare = || {
                                let changes = self
                                    .resources
                                    .services
                                    .plan(attempt.generation(), &Action::Start)
                                    .map_err(|_| Unavailable)?;
                                let mut j =
                                    self.resources.journal.lock().map_err(|_| Unavailable)?;
                                if j.checkpoint() != 0 {
                                    return Err(Unavailable);
                                }
                                j.prepare(attempt.generation(), changes)
                                    .map_err(|_| Unavailable)
                            };
                            if let Err(e) = prepare() {
                                let _ = live.cancel_start(attempt);
                                return Err(e);
                            }
                        }
                        if fresh && !watch {
                            let host = Arc::downgrade(h);
                            let client = c.clone();
                            let original = control(h, c, path);
                            self.resources
                                .services
                                .authorize_start(Some(Arc::new(move || {
                                    original.is_some()
                                        && host
                                            .upgrade()
                                            .is_some_and(|h| control(&h, &client, path) == original)
                                })));
                        }
                        let result = if watch {
                            live.complete_paired_viewer(attempt, answer, || {
                                Some((device(c), viewer(h, c, path).filter(|_| current())?))
                            })
                        } else {
                            live.complete_paired_start(attempt, answer, || {
                                Some((device(c), control(h, c, path).filter(|_| current())?))
                            })
                            .map(|s| s.attachment)
                        };
                        if fresh && !watch {
                            self.resources.services.authorize_start(None);
                        }
                        let member = match result {
                            Ok(m) => m,
                            Err(e) => {
                                if fresh && !live.has_pending_cleanup() {
                                    self.resources.recover().map_err(|_| Unavailable)?
                                }
                                return Err(error(e));
                            }
                        };
                        if handoff {
                            // Drop the retired controller's visit and receipts
                            // before publishing the replacement.
                            book.prune(h, &mut live);
                        }
                        if member.role == Role::Control
                            && let Some(session) = live.owned_session()
                        {
                            self.resources
                                .services
                                .controller_admitted(session, &member);
                        }
                        let visit = book.number();
                        let scope = self.resources.services.presentation();
                        if member.role == Role::Control
                            && scope == "desktop"
                            && let Err(e) = live.switch_presentation(
                                &member,
                                butterpollo_session::workstation::PresentationTarget::Desktop,
                                None,
                            )
                        {
                            // Disconnect the newly admitted owner so it cannot stay
                            // orphaned without a visit record or idle deadline.
                            let _ = live.disconnect(&member.device);
                            book.prune(h, &mut live);
                            return Err(error(e));
                        }
                        let result = ticket(h, &live, &member, id, &scope);
                        book.visits.push(Visit {
                            member,
                            client: c.clone(),
                            key,
                            visit,
                            since: now(),
                            deadline: Instant::now() + Duration::from_secs(30),
                            connected: false,
                            fenced: false,
                            last_active: Instant::now(),
                        });
                        book.update(h);
                        result
                    }
                    action => {
                        let m = book.verify(c, path, &req.attachment, req.generation)?;
                        live.workstation()
                            .ok_or(Stale)?
                            .validate_attachment(&m)
                            .map_err(|_| Stale)?;
                        match action {
                            End { .. } => {
                                live.end(&device(c), m.generation, EndConfirmation::EndConfirmed)
                                    .map_err(error)?;
                                book.prune(h, &mut live);
                                // v1 only has Ticket/Refused replies. Echo the retired
                                // visit as the acknowledgement. It can never bind again.
                                ticket(h, &live, &m, id, "released")
                            }
                            Restart { .. } => {
                                self.run(&mut live, Action::RestartApps, || {
                                    control(h, c, path).is_some()
                                })?;
                                live.detach().map_err(error)?;
                                book.prune(h, &mut live);
                                ticket(h, &live, &m, id, "released")
                            }
                            // A handoff by the attached controller releases
                            // only that exact verified attachment.
                            Disconnect {} | Handoff {} => {
                                live.disconnect(&m.device).map_err(error)?;
                                book.prune(h, &mut live);
                                ticket(h, &live, &m, id, "released")
                            }
                            SwitchPresentation {
                                target,
                                disconnect_viewers,
                                reauthorize_viewers,
                            } => {
                                use butterpollo_session::workstation::{
                                    PresentationTarget as CoreTarget, ViewerSharingDecision,
                                };
                                if m.role != Role::Control {
                                    return Err(Denied);
                                }
                                let desktop = target == wire::PresentationTarget::Desktop;
                                let scope = if desktop { "desktop" } else { "apps" };
                                let previous = self.resources.services.presentation();
                                if previous == scope {
                                    // Same-target requests are clean no-ops matching browser
                                    // `work-switch-presentation`: never demand fresh consent,
                                    // revoke grants/invitations, or bump the revision.
                                    ticket(h, &live, &m, id, scope)
                                } else {
                                    if desktop
                                        && !self
                                            .resources
                                            .services
                                            .capabilities()
                                            .desktop_presentation
                                    {
                                        return Ok(refused(
                                            id,
                                            wire::RefusalReason::NotPermitted,
                                            "Full desktop presentation is not available on this host.",
                                        ));
                                    }
                                    let live_viewers: Vec<_> = book
                                        .visits
                                        .iter()
                                        .filter(|v| !v.fenced && v.member.role == Role::Viewer)
                                        .collect();
                                    let active_browser = book.active_browser_viewers();
                                    let audience: std::collections::BTreeSet<u64> = live_viewers
                                        .iter()
                                        .map(|v| v.visit)
                                        .chain(active_browser.iter().copied())
                                        .collect();
                                    let mut decision = None;
                                    if desktop {
                                        if !reauthorize_viewers.is_empty() {
                                            if disconnect_viewers {
                                                return Err(Invalid);
                                            }
                                            let accepted: std::collections::BTreeSet<u64> =
                                                reauthorize_viewers.iter().copied().collect();
                                            if accepted.len() != reauthorize_viewers.len() {
                                                return Err(Invalid);
                                            }
                                            if accepted != audience {
                                                return Ok(refused(
                                                    id,
                                                    wire::RefusalReason::RevisionConflict,
                                                    "The active viewer list changed before switching to the full desktop. Refresh and retry.",
                                                ));
                                            }
                                            let mut approved: std::collections::BTreeSet<String> =
                                                live_viewers
                                                    .iter()
                                                    .map(|v| v.member.device.clone())
                                                    .collect();
                                            approved.extend(book.browser_viewer_devices(&live));
                                            decision = Some(
                                                ViewerSharingDecision::ReauthorizeViewers(approved),
                                            );
                                        } else if disconnect_viewers {
                                            decision =
                                                Some(ViewerSharingDecision::DisconnectViewers);
                                        } else if !audience.is_empty() {
                                            return Ok(refused(
                                                id,
                                                wire::RefusalReason::ConfirmRequired,
                                                "Confirm whether to disconnect or reauthorize active viewers before sharing the full desktop.",
                                            ));
                                        } else if !book.browser_viewer_devices(&live).is_empty() {
                                            // Only unredeemed or unauthenticated browser joins
                                            // hold viewer attachments. Nobody is watching yet, so
                                            // retire them rather than refuse the switch.
                                            decision =
                                                Some(ViewerSharingDecision::DisconnectViewers);
                                        }
                                    }
                                    let core_target = if desktop {
                                        CoreTarget::Desktop
                                    } else {
                                        CoreTarget::Apps
                                    };
                                    // Validate and stage the capture switch BEFORE mutating
                                    // coordinator state or retiring viewers so failures leave
                                    // presentation, audience, grants and invitations intact.
                                    let prepared = self
                                        .resources
                                        .services
                                        .prepare_presentation(&m, scope)
                                        .map_err(|_| Unavailable)?;
                                    live.switch_presentation(&m, core_target, decision)
                                        .map_err(error)?;
                                    self.resources.services.commit_presentation(prepared);
                                    if desktop {
                                        book.finish_desktop_switch(h, None, disconnect_viewers);
                                    }
                                    book.prune(h, &mut live);
                                    book.update(h);
                                    ticket(h, &live, &m, id, scope)
                                }
                            }
                            _ => unreachable!(),
                        }
                    }
                }
            }
            Request::Files(req) => {
                let owner = book.verify(c, path, &req.attachment, req.generation)?;
                let authority = control(h, c, path).ok_or(Denied)?;
                let allowed = || {
                    !cancel.load(Ordering::Acquire)
                        && control(h, c, path).as_ref() == Some(&authority)
                };
                let (revision, policy) = live.share_policy().ok_or(Unavailable)?;
                if let wire::FilesOperation::PrepareUpload { share, .. } = &req.operation
                    && !policy.can_write_share(
                        butterpollo_session::workstation::transfer::ShareId::new(*share)
                            .map_err(|_| Invalid)?,
                    )
                {
                    return Err(Denied);
                }
                // Only Stat hashes an entire object. Re-enter in the normal
                // live -> book order and reject stale/duplicate completions.
                let pin = if let wire::FilesOperation::Stat { share, entry } = req.operation {
                    drop(book);
                    drop(live);
                    let pin = self
                        .resources
                        .services
                        .stage_stat(&owner, share, entry)
                        .map_err(|_| Unavailable)?;
                    live = self.live.lock().map_err(|_| Unavailable)?;
                    live.recheck_isolation().map_err(error)?;
                    book = self.book.lock().map_err(|_| Unavailable)?;
                    book.prune(h, &mut live);
                    if !allowed()
                        || book.browser_controls()
                        || book.verify(c, path, &req.attachment, req.generation)? != owner
                        || live
                            .share_policy()
                            .is_none_or(|(current, _)| current != revision)
                        || !live
                            .workstation()
                            .is_some_and(|s| s.validate_attachment(&owner).is_ok())
                    {
                        return Err(Stale);
                    }
                    if let Some(old) = book
                        .receipts
                        .iter()
                        .find(|r| r.id == id && r.device == c.uuid && r.path == path)
                    {
                        return if old.fingerprint == fp {
                            Ok(old.reply.clone())
                        } else {
                            Err(Conflict)
                        };
                    }
                    pin
                } else {
                    None
                };
                let reply = self
                    .resources
                    .services
                    .browse(&owner, &req, pin, book.revision, &allowed)
                    .map_err(|_| Unavailable)?;
                if !allowed()
                    || reply.policy_revision != revision
                    || reply.generation != owner.generation
                    || reply.request_id != req.request_id
                {
                    return Err(Stale);
                }
                reply.validate().map_err(|_| Unavailable)?;
                live.recheck_isolation().map_err(error)?;
                json!(reply)
            }
            other => self.operation(
                h, c, path, &grant, &facts, &mut live, &mut book, inventory, other,
            )?,
        };
        if let Some(attachment) = book
            .visits
            .iter()
            .find(|v| !v.fenced && v.member.device == c.uuid && v.member.path == path)
            .map(|v| v.member.id)
        {
            if book
                .receipts
                .iter()
                .filter(|r| r.attachment == attachment)
                .count()
                >= native::MAX_LEDGER_ENTRIES
                && let Some(index) = book
                    .receipts
                    .iter()
                    .position(|r| r.attachment == attachment)
            {
                book.receipts.remove(index);
            }
            let mut cached = reply.clone();
            if let Some(fields) = cached.as_object_mut() {
                // A retry can recover the summary, never the one-time browser code.
                fields.remove("issued");
            }
            book.receipts.push_back(Receipt {
                device: c.uuid.clone(),
                path,
                id,
                fingerprint: fp,
                reply: cached,
                attachment,
            });
        }
        Ok(reply)
    }
    fn management(&self, h: &Shared, op: Management) -> Reply {
        self.console(h, op)
    }
    fn browser(&self, h: &Shared, cmd: BrowserCommand) -> Reply {
        self.signal(h, cmd)
    }
    fn tick(&self, h: &Shared) {
        let Ok(mut live) = self.live.try_lock() else {
            return;
        };
        self.resources.services.expire_files();
        live.expire_start();
        if matches!(
            live.phase(),
            CoordinatorPhase::Active | CoordinatorPhase::Detached
        ) && live.recheck_isolation().is_err()
        {
            self.bump_auth_epoch();
        }
        let Ok(mut book) = self.book.try_lock() else {
            return;
        };
        book.prune(h, &mut live);
        for v in &book.visits {
            if !v.connected
                && !(v.member.role == Role::Control && book.browser_controls())
                && Instant::now() >= v.deadline
                && live
                    .workstation()
                    .is_some_and(|s| s.validate_attachment(&v.member).is_ok())
            {
                let _ = live.disconnect(&v.member.device);
                self.bump_auth_epoch();
            }
        }
        let phase_before = live.phase();
        book.idle(&mut live);
        if live.phase() != phase_before {
            self.bump_auth_epoch();
        }
        book.prune(h, &mut live);
    }
    fn accept(&self, h: &Shared, c: Client, path: AccessPath, stream: listener::Stream) {
        self.connect(h, c, path, stream)
    }
}

impl Request {
    fn identity(&self) -> (u64, [u8; 32]) {
        use sha2::{Digest, Sha256};
        fn digest(label: u8, id: u64, v: &impl Serialize) -> (u64, [u8; 32]) {
            let mut hash = Sha256::new();
            hash.update([label]);
            hash.update(serde_json::to_vec(v).expect("bounded request"));
            (id, hash.finalize().into())
        }
        match self {
            Self::Status => unreachable!(),
            Self::Session(r) => digest(1, r.request_id, r),
            Self::Viewers(r) => digest(2, r.request_id, r),
            Self::Displays(r) => digest(3, r.request_id, r),
            Self::Apps(r) => digest(4, r.request_id, r),
            Self::Manage(r) => digest(5, r.request_id, r),
            Self::Browser(r) => digest(6, r.request_id, r),
            Self::Files(r) => digest(7, r.request_id, r),
        }
    }
}

impl<D: ChildDesktop> Engine<D> {
    pub(super) fn bump_auth_epoch(&self) {
        self.auth_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn watch_owner_grant(
        &self,
        h: &Shared,
        live: &Live<D>,
        member: &Attachment,
    ) -> Option<Arc<dyn Fn() -> bool + Send + Sync>> {
        let client = {
            let book = self.book.lock().ok()?;
            book.visits
                .iter()
                .find(|v| !v.fenced && v.member == *member)
                .map(|v| v.client.clone())?
        };
        let access = control(h, &client, member.path)?;
        let watch = live.watch_controller_grant(member, &access)?;
        Some(Arc::new(watch))
    }

    fn inventory(&self, live: &Live<D>) -> Result<Inventory, ErrorCode> {
        if matches!(
            live.phase(),
            CoordinatorPhase::Active | CoordinatorPhase::Detached
        ) {
            self.resources
                .services
                .inventory(live.owned_session().ok_or(Unavailable)?)
                .map_err(|_| Unavailable)
        } else {
            Ok(Inventory::default())
        }
    }
    fn run(
        &self,
        live: &mut Live<D>,
        action: Action,
        allowed: impl Fn() -> bool,
    ) -> Result<Inventory, ErrorCode> {
        live.recheck_isolation().map_err(error)?;
        let s = live.owned_session().ok_or(Stale)?;
        if !allowed() {
            return Err(Denied);
        }
        let result = self.resources.apply(s.generation, &action, || {
            // Planning and the journal flush can outlive a permission. Treat
            // a revoked command as a failed mutation while rollback is armed.
            if !allowed() {
                return Err(ProviderError::Unavailable);
            }
            self.resources.services.execute(s, &action, &allowed)?;
            allowed().then_some(()).ok_or(ProviderError::Unavailable)
        });
        live.recheck_isolation().map_err(error)?;
        if !allowed() {
            return Err(Denied);
        }
        result.map_err(|_| Unavailable)?;
        self.inventory(live)
    }
    #[allow(clippy::too_many_arguments)]
    fn operation(
        &self,
        h: &Shared,
        c: &Client,
        path: AccessPath,
        grant: &CallerGrant,
        facts: &Facts,
        live: &mut Live<D>,
        book: &mut Book,
        mut inv: Inventory,
        r: Request,
    ) -> Reply {
        macro_rules! checked {
            ($req:expr,$decide:ident) => {{
                if let OpVerdict::Refused(e) = native::$decide(&$req, grant, facts) {
                    use wire::RefusalReason::*;
                    return Err(match e.reason {
                        InvalidRequest => Invalid,
                        RevisionConflict => Conflict,
                        StaleAttachment => Stale,
                        NotActive | AlreadyAttached => ErrorCode::NoSession,
                        _ => Denied,
                    });
                }
                book.verify(c, path, &$req.attachment, $req.generation)?
            }};
        }
        let authority = control(h, c, path);
        let allowed = || authority.is_some() && control(h, c, path) == authority;
        match r {
            Request::Viewers(req) => {
                let owner = checked!(req, decide_viewers);
                match req.operation {
                    wire::ViewersOperation::Invite { device } => {
                        if owner.role != Role::Control || !allowed() {
                            return Err(Denied);
                        }
                        let candidate = book
                            .viewer_candidates(h)?
                            .into_iter()
                            .find(|target| {
                                target.handle(&req.attachment) == device
                                    || target.device_key() == device
                            })
                            .ok_or(Denied)?;
                        if !allowed() || !candidate.current() {
                            return Err(Denied);
                        }
                        book.invitations
                            .retain(|(_, other, _)| other.device_key() != candidate.device_key());
                        book.invitations.push((
                            owner.id,
                            candidate,
                            Instant::now() + Duration::from_secs(60),
                        ));
                        book.update(h);
                    }
                    wire::ViewersOperation::Remove { viewer } => {
                        if let Some(target) = book
                            .visits
                            .iter()
                            .find(|v| v.visit == viewer && v.member.role == Role::Viewer)
                        {
                            live.stop_sharing_with(&owner, target.member.id)
                                .map_err(error)?;
                            book.prune(h, live);
                        } else if book.has_viewer(viewer) {
                            book.remove_browser(h, viewer);
                            // Retire the synthetic browser-viewer attachment now,
                            // not on the next tick, once no grant needs it.
                            book.prune(h, live);
                        } else {
                            return Err(Stale);
                        }
                    }
                    wire::ViewersOperation::List {} => {}
                }
                let mut viewers: Vec<wire::ViewerEntry> = book
                    .visits
                    .iter()
                    .filter(|v| {
                        !v.fenced
                            && v.member.role == Role::Viewer
                            && v.member.presentation == owner.presentation
                    })
                    .map(|v| wire::ViewerEntry {
                        visit: v.visit,
                        role: wire::WorkRole::Viewer,
                        device: v.client.name.clone(),
                        since_unix_ms: v.since,
                    })
                    .collect();
                viewers.extend(book.connected_browser_viewer_entries(owner.presentation));
                let invitees = if owner.role == Role::Control {
                    let entries = book.viewer_invitees(h, &owner, &req.attachment)?;
                    if !allowed() {
                        return Err(Denied);
                    }
                    Some(entries)
                } else {
                    None
                };
                Ok(json!(wire::Viewers {
                    generation: facts.generation,
                    revision: book.revision,
                    request_id: req.request_id,
                    viewers,
                    invitees,
                }))
            }
            Request::Displays(req) => {
                let m = checked!(req, decide_displays);
                if !matches!(req.operation, wire::DisplaysOperation::Get {}) {
                    inv = self.run(live, Action::Displays(req.operation), allowed)?;
                    book.update(h);
                }
                Ok(json!(wire::Displays {
                    generation: m.generation,
                    revision: book.revision,
                    request_id: req.request_id,
                    displays: inv.displays
                }))
            }
            Request::Apps(req) => {
                let m = checked!(req, decide_apps);
                match req.operation {
                    wire::AppsOperation::List {} => {}
                    wire::AppsOperation::Launch { app_id } => {
                        let authorized = || {
                            allowed()
                                && self
                                    .resources
                                    .services
                                    .approved()
                                    .is_some_and(|apps| apps.contains_key(&app_id))
                        };
                        if !authorized() {
                            return Err(Denied);
                        }
                        // The supervisor owns the suspended job and its rollback.
                        // A running application belongs to the user on disconnect.
                        (self.launch_app)(live, &*self.resources.services, &m, app_id, &authorized)
                            .map_err(error)?;
                        book.update(h);
                        inv = self.inventory(live)?;
                    }
                    wire::AppsOperation::Transfer { app_id, .. }
                    | wire::AppsOperation::CloseWindow { app_id } => {
                        if !self
                            .resources
                            .services
                            .approved()
                            .is_some_and(|apps| apps.contains_key(&app_id))
                        {
                            return Err(Denied);
                        }
                        inv = self.run(live, Action::Apps(req.operation), allowed)?;
                        book.update(h);
                    }
                }
                if m.role == Role::Viewer {
                    let selected = self.publisher_windows(book, &m)?;
                    inv.apps
                        .retain(|a| selected.iter().any(|s| s.id == a.app_id));
                }
                Ok(json!(wire::Apps {
                    generation: m.generation,
                    revision: book.revision,
                    request_id: req.request_id,
                    apps: inv.apps
                }))
            }
            Request::Manage(req) => {
                let m = checked!(req, decide_manage);
                use wire::ManageOperation::*;
                match req.operation {
                    ListPeripherals {} | ListProcesses {} => {}
                    _ => {
                        match req.operation {
                            TerminateProcess {
                                pid,
                                created_unix_ms,
                            } => verify_process(live, &inv, pid, created_unix_ms)?,
                            AttachPeripheral { peripheral } | DetachPeripheral { peripheral } => {
                                let p = inv
                                    .peripherals
                                    .iter()
                                    .find(|p| p.id == peripheral)
                                    .ok_or(Stale)?;
                                if !grant.as_status().peripherals.contains(&p.class) {
                                    return Err(Denied);
                                }
                            }
                            _ => {}
                        }
                        inv = self.run(live, Action::Manage(req.operation), allowed)?;
                        book.update(h);
                    }
                }
                if m.role != Role::Control {
                    inv.processes.clear();
                    inv.terminal = None
                }
                if !grant.can_use_terminal() {
                    inv.terminal = None
                }
                inv.peripherals
                    .retain(|p| grant.as_status().peripherals.contains(&p.class));
                Ok(json!(wire::Manage {
                    generation: m.generation,
                    revision: book.revision,
                    request_id: req.request_id,
                    processes: inv.processes,
                    peripherals: inv.peripherals,
                    terminal: inv.terminal
                }))
            }
            Request::Browser(req) => {
                let m = checked!(req, decide_browser);
                if m.role != Role::Control || !allowed() {
                    return Err(Denied);
                }
                book.browser_grant(h, m, req, live)
            }
            _ => unreachable!(),
        }
    }
    fn publisher_windows(
        &self,
        book: &Book,
        m: &Attachment,
    ) -> Result<Vec<butterpollo_session::workstation::supervisor::Application>, ErrorCode> {
        let publisher = book.publisher(m).ok_or(Stale)?;
        self.resources
            .services
            .windows(publisher, m)
            .map_err(|_| Unavailable)
    }
    pub(super) fn windows(
        &self,
        m: &Attachment,
    ) -> Option<(
        Attachment,
        Vec<butterpollo_session::workstation::supervisor::Application>,
    )> {
        let book = self.book.lock().ok()?;
        let publisher = book.publisher(m)?.clone();
        let windows = self.publisher_windows(&book, m).ok()?;
        let approved = self.resources.services.approved()?;
        windows
            .iter()
            .all(|w| {
                self.resources.services.can_stream(m, w.id)
                    && w.reopen
                        .is_none_or(|r| approved.get(&w.id).is_some_and(|refs| refs.contains(&r)))
            })
            .then_some((publisher, windows))
    }
    fn connect(&self, h: &Shared, c: Client, path: AccessPath, stream: listener::Stream) {
        let Some((member, socket)) = (|| {
            let mut live = self.live.lock().ok()?;
            live.recheck_isolation().ok()?;
            let mut book = self.book.lock().ok()?;
            book.prune(h, &mut live);
            let browser_controls = book.browser_controls();
            let v = book.visits.iter_mut().find(|v| {
                !v.fenced
                    && v.member.device == c.uuid
                    && !(v.member.role == Role::Control
                        && (browser_controls || self.resources.services.browser_pending(&v.member)))
                    && v.member.path == path
                    && v.client.cert == c.cert
                    && !v.connected
                    && v.deadline > Instant::now()
            })?;
            if !authorized(h, v) {
                return None;
            }
            let cert = c.der().ok()?;
            let member = v.member.clone();
            let socket = rubylight_wire::work_bind::transport::ServerTransport::new(
                stream,
                &cert,
                &member.workspace_token(),
                member.generation,
                Duration::from_secs(15),
            )
            .ok()?;
            v.connected = true;
            Some((member, socket))
        })() else {
            return;
        };
        let id = socket.connection_id();
        (self.serve)(self, h, member.clone(), socket);
        if let Ok(mut live) = self.live.lock() {
            let _ = live.member_lost(&id);
            // An unbound viewer can close before the first video request.
            if live
                .workstation()
                .is_some_and(|s| s.validate_attachment(&member).is_ok())
            {
                let _ = live.disconnect(&member.device);
            }
            self.bump_auth_epoch();
            if let Ok(mut book) = self.book.lock() {
                book.prune(h, &mut live)
            }
        }
    }
    pub(super) fn activity(&self, m: &Attachment) {
        if let Ok(mut book) = self.book.lock()
            && let Some(v) = book.visits.iter_mut().find(|v| v.member.id == m.id)
        {
            v.last_active = Instant::now()
        }
    }
}
fn authorized(h: &Shared, v: &Visit) -> bool {
    match v.member.role {
        Role::Control => {
            control(h, &v.client, v.member.path).is_some_and(|a| a.device_key() == v.key)
        }
        Role::Viewer => {
            viewer(h, &v.client, v.member.path).is_some_and(|a| a.device_key() == v.key)
        }
    }
}
fn verify_process<D: ChildDesktop>(
    live: &Live<D>,
    inv: &Inventory,
    pid: u32,
    start: u64,
) -> Result<(), ErrorCode> {
    if pid == 0
        || start == 0
        || live
            .owned_session()
            .is_none_or(|s| s.identity.worker_pid == pid)
        || !inv
            .processes
            .iter()
            .any(|p| p.kind == wire::ProcessKind::App && p.pid == pid && p.created_unix_ms == start)
    {
        return Err(Stale);
    }
    Ok(())
}

/// Computes `(blocked, provider_ready)` for `GET /workstation/status` and `Facts`.
///
/// Temporary admission contention (`admission_pending` / `CoordinatorPhase::Starting`)
/// clears `provider_ready` so competing admissions do not see `ready: true`, without
/// marking the underlying phase `Blocked` or disturbing an active attachment.
fn status_readiness<P: butterpollo_session::workstation::provider::WorkstationProvider>(
    live: &Coordinator<P>,
    journal: &Mutex<RecoveryJournalV2>,
) -> (bool, bool) {
    let journal_dirty = matches!(
        live.phase(),
        CoordinatorPhase::Idle | CoordinatorPhase::Ended
    ) && journal
        .lock()
        .map_or(true, |journal| journal.checkpoint() != 0);
    let blocked =
        live.phase() == CoordinatorPhase::Blocked || live.has_pending_cleanup() || journal_dirty;
    let admission_busy = live.admission_pending() || live.phase() == CoordinatorPhase::Starting;
    (blocked, !blocked && !admission_busy)
}

#[cfg(test)]
mod readiness_tests {
    use super::*;
    use crate::workstation::recovery::{Mutation, Step};
    use butterpollo_session::workstation::{
        ClipboardBoundary, DeviceBoundary, Effects, InputBoundary, MediaBoundary, SessionEvidence,
        SessionIdentity,
        access::Grant,
        provider::{ProviderFrame, ProviderStart, WorkstationProvider},
    };
    use std::sync::atomic::AtomicU64;

    struct StubProvider {
        next: AtomicU64,
    }

    impl StubProvider {
        fn new() -> Self {
            Self {
                next: AtomicU64::new(1),
            }
        }
        fn identity() -> SessionIdentity {
            SessionIdentity {
                provider: "stub".into(),
                session_id: 2,
                account: "S-1-5-21-1000".into(),
                logon_id: 77,
                desktop: "WinSta0\\Default".into(),
                worker_pid: 4242,
                worker_created: 99,
            }
        }
        fn evidence(&self, identity: SessionIdentity) -> IsolationEvidence {
            IsolationEvidence {
                sample: self.next.fetch_add(1, Ordering::Relaxed),
                session: SessionEvidence {
                    target: identity,
                    target_active: true,
                    console_session_id: 1,
                    console_account: "S-1-5-21-1000".into(),
                    console_active: true,
                },
                media: MediaBoundary {
                    display_lease: 13,
                    audio_lease: 11,
                    display_bound: true,
                    audio_bound: true,
                },
                input: InputBoundary {
                    desktop_lease: 12,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ClipboardBoundary {
                    clipboard_lease: 14,
                    isolated: true,
                },
                device: DeviceBoundary {
                    device_lease: 15,
                    isolated: true,
                },
            }
        }
    }

    impl WorkstationProvider for StubProvider {
        fn initialize(
            &mut self,
            request: &ProviderStart,
        ) -> Result<ProviderSession, ProviderError> {
            Ok(ProviderSession {
                generation: request.generation,
                identity: Self::identity(),
            })
        }
        fn observe(
            &mut self,
            session: &ProviderSession,
        ) -> Result<IsolationEvidence, ProviderError> {
            Ok(self.evidence(session.identity.clone()))
        }
        fn first_frame(
            &mut self,
            session: &ProviderSession,
            presentation: PresentationId,
        ) -> Result<ProviderFrame, ProviderError> {
            Ok(ProviderFrame {
                identity: session.identity.clone(),
                presentation,
                sequence: self.next.fetch_add(1, Ordering::Relaxed),
            })
        }
        fn apply_effects(&mut self, _: u64, _: Effects) -> Result<(), ProviderError> {
            Ok(())
        }
        fn shutdown(&mut self, _: u64) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("rubylight-work-readiness-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn paired_client(uuid: &str, name: &str) -> Client {
        Client {
            uuid: uuid.into(),
            name: name.into(),
            cert: butterpollo_crypto::crypto::Identity::generate()
                .unwrap()
                .certificate,
            perm: butterpollo_session::native::VIEW,
            enabled: true,
            extra: Default::default(),
        }
    }

    fn grant_control(
        store: &butterpollo_session::workstation::access::AccessStore,
        clients: &[Client],
        target: &Client,
        require_approval: bool,
    ) -> ControllerAccess {
        let snap = store.snapshot(clients).unwrap();
        let id = snap
            .devices
            .iter()
            .find(|d| d.name == target.name)
            .expect("paired device in snapshot")
            .id
            .clone();
        let _ = store
            .update(
                clients,
                butterpollo_session::workstation::access::Update::Grant {
                    expected_revision: snap.revision,
                    id,
                    grant: Grant {
                        view: true,
                        control: true,
                        require_approval,
                        ..Default::default()
                    },
                },
            )
            .unwrap();
        store
            .control_evidence(clients, target, AccessPath::Lan)
            .expect("control evidence")
    }

    #[test]
    fn pending_admission_and_dirty_journal_gate_readiness_without_blocking_live_sessions() {
        let dir = TempDir::new();
        let journal = Mutex::new(RecoveryJournalV2::open(dir.path()).unwrap());
        let mut live = Coordinator::new(StubProvider::new());
        let store = butterpollo_session::workstation::access::AccessStore::new(dir.path());
        let client_a = paired_client("dev-a", "Laptop");
        let client_b = paired_client("dev-b", "Mac Studio");
        let clients = vec![client_a.clone(), client_b.clone()];
        let access_a = grant_control(&store, &clients, &client_a, false);
        let access_b = grant_control(&store, &clients, &client_b, true);

        // 1. Clean verified Idle -> not blocked, ready=true.
        assert_eq!(status_readiness(&live, &journal), (false, true));

        // 2. Dirty idle recovery journal -> blocked=true, ready=false.
        journal
            .lock()
            .unwrap()
            .prepare(
                1,
                vec![Mutation {
                    owner: "workstation".into(),
                    generation: 1,
                    step: Step::Desktop,
                    resource: "child".into(),
                    previous: Value::Null,
                    desired: Value::Bool(true),
                }],
            )
            .unwrap();
        assert_eq!(status_readiness(&live, &journal), (true, false));

        // Clean journal again before starting.
        struct NoopRecovery;
        impl crate::workstation::recovery::Recovery for NoopRecovery {
            fn restore_if_owned(
                &self,
                _: &Mutation,
            ) -> anyhow::Result<crate::workstation::recovery::Outcome> {
                Ok(crate::workstation::recovery::Outcome::AlreadyReleased)
            }
        }
        journal.lock().unwrap().unwind(0, &NoopRecovery).unwrap();
        assert_eq!(status_readiness(&live, &journal), (false, true));

        // 3. Pending Start reservation (awaiting local approval): NOT blocked, ready=false.
        let pres = PresentationId::new();
        let attempt = live
            .begin_paired_start(
                DeviceSession::new("dev-a", true, true),
                access_a.clone(),
                pres,
                LockPolicy::DisconnectOnLock,
            )
            .unwrap();
        assert_eq!(live.phase(), CoordinatorPhase::Starting);
        assert!(live.admission_pending());
        assert_eq!(status_readiness(&live, &journal), (false, false));

        // 4. Complete Start -> Active, not blocked, ready=true.
        let session = live
            .complete_paired_start(attempt, None, || {
                Some((DeviceSession::new("dev-a", true, true), access_a.clone()))
            })
            .unwrap();
        assert_eq!(live.phase(), CoordinatorPhase::Active);
        assert_eq!(status_readiness(&live, &journal), (false, true));

        // 5. Pending Handoff admission on Active session: NOT blocked (preserves active session!),
        //    ready=false until the approval resolves.
        let handoff = live
            .begin_paired_handoff(
                &session.attachment,
                DeviceSession::new("dev-b", true, true),
                access_b,
                pres,
            )
            .unwrap();
        assert_eq!(live.phase(), CoordinatorPhase::Active);
        assert!(live.admission_pending());
        assert_eq!(status_readiness(&live, &journal), (false, false));
        live.cancel_start(handoff).unwrap();
        assert_eq!(status_readiness(&live, &journal), (false, true));

        // 6. Detached -> ready=true; pending Resume -> NOT blocked, ready=false.
        let _ = live.detach().unwrap();
        assert_eq!(live.phase(), CoordinatorPhase::Detached);
        assert_eq!(status_readiness(&live, &journal), (false, true));
        let resume = live
            .begin_paired_resume(DeviceSession::new("dev-a", true, true), access_a, pres)
            .unwrap();
        assert_eq!(live.phase(), CoordinatorPhase::Detached);
        assert!(live.admission_pending());
        assert_eq!(status_readiness(&live, &journal), (false, false));
        live.cancel_start(resume).unwrap();
        assert_eq!(status_readiness(&live, &journal), (false, true));
    }
}
