//! Installed Work services. The host holds only authenticated worker pipes,
//! locally pinned executable approvals and attachment-scoped transport state.
//! Every Windows capture and input operation runs in the limited child.
pub(super) mod child;
mod displays;
mod files;
pub use files::browser::{BrowserAccess, BrowserChannel};
mod startup;
use butterpollo_session::workstation::setup::WorkstationProvisioning;
#[cfg(test)]
pub(crate) use startup::set_cleanup_pending_for_test;
pub use startup::{
    STALE_SETUP, StartupBlocker, blocker, cleanup_pending, configure, host_reserved_ports,
    provisioning, provisioning_revision, readiness, setup_state, start,
};
pub(crate) use startup::{Setup, cleanup_pending_at};

use super::{
    recovery::{Mutation, Outcome, Recovery, Step},
    worker::{
        Action, BrowserDriverClaim, FileCompletion, FileRequest, Inventory, Result, Services,
    },
};
use crate::state::{Host, Shared};
use anyhow::ensure;
use butterpollo_session::workstation::{
    Attachment, AttachmentId, Effects, IsolationEvidence, PresentationId, Role,
    catalog::Approved,
    presentation::{
        bridge::AccessUnit,
        feed::{input::Event, video::Topology},
    },
    provider::{ProviderError::Unavailable, ProviderFrame, ProviderSession, audio, clipboard},
    supervisor::Application,
    transfer::{service, storage::PinnedSource},
};
use butterpollo_win_io::workstation::{
    self,
    supervisor::service::{Answer, Operation, WorkerLink, bulk::Payload},
};
use rubylight_native_api::workstation as wire;
use serde_json::Value;
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// The only interface to the browser transport. The implementation never
/// receives a gaming host, game credentials, or the ordinary input sink.
pub trait BrowserPeers: Send + Sync {
    fn signal(
        &self,
        visit: u64,
        session: BrowserSession,
        message: &Value,
    ) -> anyhow::Result<Option<Value>>;
    fn video(&self, member: &Attachment, unit: &AccessUnit) -> bool;
    fn pending(&self, member: &Attachment) -> bool;
    fn alive(&self, _visit: u64) -> bool {
        false
    }
    fn close(&self, visit: u64);
    fn close_member(&self, _member: &Attachment) -> Vec<u64> {
        Vec::new()
    }
    fn pending_visits(&self, _member: &Attachment) -> Vec<u64> {
        Vec::new()
    }
    fn interrupt(&self);
}
pub type BrowserInputHandler = Arc<dyn Fn(Event, Option<(i16, bool)>) -> bool + Send + Sync>;

#[derive(Clone, Copy, Default)]
pub struct BrowserSurface {
    pub revision: u64,
    pub size: (u32, u32),
}
pub type BrowserSurfaceState = Arc<std::sync::RwLock<BrowserSurface>>;

#[derive(Clone)]
pub struct BrowserSession {
    pub access: Option<BrowserAccess>,
    pub member: Attachment,
    pub control: bool,
    pub current: Arc<dyn Fn() -> bool + Send + Sync>,
    pub input: BrowserInputHandler,
    pub surface: BrowserSurfaceState,
    pub connected: Arc<AtomicBool>,
    pub release: Arc<dyn Fn() + Send + Sync>,
}
/// Resolve candidates only for the address family configured on this host.
pub fn browser_addresses(bind: std::net::IpAddr) -> Vec<std::net::IpAddr> {
    if !bind.is_unspecified() {
        return vec![bind];
    }
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| {
            i.oper_status == if_addrs::IfOperStatus::Up
                && !i.is_loopback()
                && i.ip().is_ipv4() == bind.is_ipv4()
        })
        .map(|i| i.ip())
        .collect()
}
pub(super) fn credential(
    h: &Shared,
    m: &Attachment,
) -> Option<butterpollo_session::workstation::access::ControllerAccess> {
    let paired = h.paired.read().ok()?;
    let c = paired.clients.iter().find(|c| c.uuid == m.device)?;
    h.work_access.control_evidence(&paired.clients, c, m.path)
}
struct Observation {
    controller: Option<butterpollo_session::workstation::AttachmentId>,
    pinned: Option<(butterpollo_session::workstation::AttachmentId, u64)>,
    session: ProviderSession,
    at: Instant,
    audio: (u64, u64),
}
struct BrowserDecision {
    owner: Attachment,
    visit: u64,
    generation: u64,
    epoch: u64,
    access: butterpollo_session::workstation::access::ControllerAccess,
}
struct Counters {
    since: Instant,
    frames: u64,
    bytes: u64,
}
impl Default for Counters {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            bytes: 0,
        }
    }
}
pub struct WindowsServices {
    host: Weak<Host>,
    pub(super) worker: WorkerLink,
    pub(super) playback: bool,
    pub(super) microphone: bool,
    initial: u64,
    desktop_id: u64,
    browser_app: AtomicU64,
    browser_surface: BrowserSurfaceState,
    terminal_id: u64,
    surfaces: Mutex<std::collections::BTreeMap<u64, u64>>,
    desktop_verified: AtomicBool,
    selected: Arc<AtomicU64>,
    transfers: Mutex<std::collections::BTreeMap<u64, (u64, u64)>>,
    started: AtomicBool,
    playback_route: Arc<AtomicU64>,
    microphone_route: Arc<AtomicU64>,
    listening: Arc<AtomicBool>,
    admission: Mutex<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    apps: Approved,
    observed: Mutex<Option<Observation>>,
    counters: Mutex<Counters>,
    epoch: Arc<AtomicU64>,
    uploads: Mutex<files::Uploads>,
    policy: Mutex<(u64, WorkstationProvisioning)>,
    sockets: Mutex<Vec<Weak<std::net::TcpStream>>>,
    browser: Arc<dyn BrowserPeers>,
    browser_live: Arc<Mutex<std::collections::BTreeSet<u64>>>,
    browser_viewers: Mutex<std::collections::BTreeMap<AttachmentId, (Attachment, Attachment)>>,
    browser_drivers: Mutex<BrowserDriverBook<AttachmentId>>,
    decision: Mutex<Option<BrowserDecision>>,
}
#[derive(Clone, Copy)]
struct BrowserDriverSlot {
    token: u64,
    stop: bool,
}
struct BrowserDriverBook<K> {
    drivers: std::collections::BTreeMap<K, BrowserDriverSlot>,
    natives: std::collections::BTreeSet<K>,
    next: u64,
}
impl<K> Default for BrowserDriverBook<K> {
    fn default() -> Self {
        Self {
            drivers: std::collections::BTreeMap::new(),
            natives: std::collections::BTreeSet::new(),
            next: 0,
        }
    }
}
impl<K: Ord + Copy> BrowserDriverBook<K> {
    fn claim(&mut self, key: K) -> BrowserDriverClaim {
        if self.natives.contains(&key) {
            return BrowserDriverClaim::Native;
        }
        if let Some(slot) = self.drivers.get(&key) {
            return if slot.stop {
                BrowserDriverClaim::Stopping
            } else {
                BrowserDriverClaim::Busy
            };
        }
        // A fresh controller gets a new attachment id, but still uses
        // the same worker's capture sources. Wait for the retiring owner.
        if !self.natives.is_empty() || !self.drivers.is_empty() {
            return BrowserDriverClaim::Stopping;
        }
        let token = self.next.checked_add(1).unwrap_or(1).max(1);
        self.next = token;
        self.drivers
            .insert(key, BrowserDriverSlot { token, stop: false });
        BrowserDriverClaim::Claimed(token)
    }
    fn release(&mut self, key: K, token: u64) -> bool {
        if self
            .drivers
            .get(&key)
            .is_some_and(|slot| slot.token == token)
        {
            self.drivers.remove(&key);
            true
        } else {
            false
        }
    }
    fn request_stop(&mut self, key: K, token: u64) -> bool {
        if let Some(slot) = self.drivers.get_mut(&key)
            && slot.token == token
        {
            slot.stop = true;
            true
        } else {
            false
        }
    }
    fn stop_requested(&self, key: K, token: u64) -> bool {
        self.drivers
            .get(&key)
            .is_some_and(|slot| slot.token == token && slot.stop)
    }
    fn capture_busy(&self, key: K) -> bool {
        !self.drivers.is_empty() || self.natives.iter().any(|id| *id != key)
    }
    fn publisher_begin(&mut self, key: K) -> bool {
        if !self.natives.insert(key) {
            return false;
        }
        for slot in self.drivers.values_mut() {
            slot.stop = true;
        }
        true
    }
    fn publisher_end(&mut self, key: K) {
        self.natives.remove(&key);
    }
    fn publisher_handoff(&mut self, key: K) -> Option<u64> {
        if self.capture_busy(key) || !self.natives.remove(&key) {
            return None;
        }
        match self.claim(key) {
            BrowserDriverClaim::Claimed(token) => Some(token),
            _ => None,
        }
    }
}
fn should_release_browser_driver(
    stop: bool,
    native: bool,
    pending: bool,
    surviving_viewer: bool,
) -> bool {
    stop || native || (!pending && !surviving_viewer)
}
fn valid_browser_viewer(issuer: &Attachment, viewer: &Attachment) -> bool {
    issuer.role == Role::Control
        && viewer.role == Role::Viewer
        && viewer.device.starts_with("browser-viewer:")
        && viewer.presentation == issuer.presentation
        && viewer.generation == issuer.generation
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedBrowserTarget {
    app: u64,
    size: (u32, u32),
}
/// An exchanged browser invitation can outlive its publisher. Remember
/// one authorized top-level source from the actual subscription for a
/// later work-attach. Never promote a dialog or terminal into that role.
fn pinned_browser_target(
    ids: &[u64],
    selected: u64,
    preferred: u64,
    initial: u64,
    allowed: impl Fn(u64) -> bool,
) -> Option<u64> {
    ids.iter()
        .copied()
        .filter(|&id| id != 0 && (selected == 0 || id == selected) && allowed(id))
        .min_by_key(|&id| (id != preferred, id != initial, id))
}

/// Resolve a browser capture target only from the current authorized process
/// snapshot. Explicit missing targets fail closed. A stale cached apps target
/// is cleared, and only currently running authorized processes may replace it.
fn resolve_browser_target(
    selected: u64,
    preferred: u64,
    desktop_id: u64,
    desktop_size: Option<(u32, u32)>,
    desktop_allowed: bool,
    initial: Option<u64>,
    running_authorized: &[(u64, (u32, u32))],
) -> (Option<ResolvedBrowserTarget>, bool) {
    let size_for = |app: u64| {
        running_authorized
            .iter()
            .find(|(id, _)| *id == app)
            .map(|(_, size)| *size)
    };
    let preferred_valid = if preferred == desktop_id {
        selected == desktop_id && desktop_allowed && desktop_size.is_some()
    } else {
        preferred != 0 && size_for(preferred).is_some()
    };
    let clear_stale = preferred != 0 && !preferred_valid;
    if selected == desktop_id {
        if !desktop_allowed {
            return (None, clear_stale);
        }
        return (
            desktop_size.map(|size| ResolvedBrowserTarget {
                app: desktop_id,
                size,
            }),
            clear_stale,
        );
    }
    if selected != 0 {
        return (
            size_for(selected).map(|size| ResolvedBrowserTarget {
                app: selected,
                size,
            }),
            clear_stale,
        );
    }
    if preferred_valid {
        return (
            Some(ResolvedBrowserTarget {
                app: preferred,
                size: size_for(preferred).expect("checked"),
            }),
            false,
        );
    }
    let Some(initial) = initial else {
        return (None, clear_stale);
    };
    let chosen = running_authorized
        .iter()
        .min_by_key(|(app, _)| (*app != initial, *app))
        .copied()
        .map(|(app, size)| ResolvedBrowserTarget { app, size });
    (chosen, clear_stale)
}
fn detach_browser_viewer_entry<K: Ord, T: PartialEq>(
    viewers: &mut std::collections::BTreeMap<K, (T, T)>,
    member: &T,
) {
    // Exact attachment identity only: a stale teardown must not remove a
    // replacement viewer that happens to reuse an identifier or label.
    viewers.retain(|_, (_, current)| current != member);
}
fn require(check: bool) -> Result<()> {
    check.then_some(()).ok_or(Unavailable)
}
fn unix_time(t: u64) -> Result<u64> {
    t.checked_div(10000)
        .and_then(|ms| ms.checked_sub(11644473600000))
        .filter(|n| *n > 0)
        .ok_or(Unavailable)
}
fn warn_file_error(op: &'static str, error: &anyhow::Error) {
    let mut user_folder = "none";
    let mut io_kind = None;
    let mut os_code = None;
    for cause in error.chain() {
        if let Some(uf) = cause.downcast_ref::<butterpollo_win_io::user_folder::UserFolderError>() {
            user_folder = match uf {
                butterpollo_win_io::user_folder::UserFolderError::NoConsoleUser => {
                    "no_console_user"
                }
                butterpollo_win_io::user_folder::UserFolderError::IdentityChanged => {
                    "identity_changed"
                }
                butterpollo_win_io::user_folder::UserFolderError::NoUserShell => "no_user_shell",
                butterpollo_win_io::user_folder::UserFolderError::InvalidName(_) => "invalid_name",
                butterpollo_win_io::user_folder::UserFolderError::NotPlainFile => "not_plain_file",
                butterpollo_win_io::user_folder::UserFolderError::OutsideFolder => "outside_folder",
                butterpollo_win_io::user_folder::UserFolderError::Io(_) => "io",
            };
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            io_kind = Some(io.kind());
            os_code = io.raw_os_error();
        }
    }
    tracing::warn!(
        op,
        user_folder,
        io_kind = ?io_kind,
        os_code = ?os_code,
        "Work file operation unavailable"
    );
}

fn video_record_into(
    out: &mut Vec<u8>,
    generation: u64,
    (window, incarnation): (u64, u64),
    packet: &[u8],
) -> bool {
    const MAX_DATAGRAM: usize = 65535;
    if generation == 0
        || window == 0
        || incarnation == 0
        || packet.is_empty()
        || packet.len() > MAX_DATAGRAM
    {
        return false;
    }
    out.clear();
    out.reserve(32 + packet.len());
    out.extend_from_slice(b"RWVD\x01\0\0\0");
    for id in [generation, window, incarnation] {
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(packet);
    true
}

fn live(h: &Shared) -> bool {
    !h.stop.load(Ordering::Acquire)
        && !h.restart.load(Ordering::Acquire)
        && !h.work_access.disconnect_pending()
}
fn current(h: &Shared, m: &Attachment) -> bool {
    live(h)
        && h.paired.read().is_ok_and(|paired| {
            paired
                .clients
                .iter()
                .find(|c| c.uuid == m.device)
                .is_some_and(|c| match m.role {
                    Role::Control => h
                        .work_access
                        .control_evidence(&paired.clients, c, m.path)
                        .is_some(),
                    Role::Viewer => h
                        .work_access
                        .viewer_evidence(&paired.clients, c, m.path)
                        .is_some(),
                })
        })
}
impl WindowsServices {
    fn browser_target(&self) -> Option<u64> {
        let id = self.browser_app.load(Ordering::Acquire);
        (id != 0 && id != self.terminal_id).then_some(id)
    }
    fn observed_session(&self) -> Option<ProviderSession> {
        self.observed
            .lock()
            .ok()?
            .as_ref()
            .map(|observation| observation.session.clone())
    }
    fn exact_browser_viewer(&self, issuer: &Attachment) -> Option<Attachment> {
        let viewers = self.browser_viewers.lock().ok()?;
        let (stored, member) = viewers.get(&issuer.id)?;
        (stored == issuer && valid_browser_viewer(issuer, member)).then(|| member.clone())
    }
    fn clear_stale_browser_selection(&self, preferred: u64) {
        let mut surface = self
            .browser_surface
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if self
            .browser_app
            .compare_exchange(preferred, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            surface.revision = surface.revision.saturating_add(1);
            surface.size = (0, 0);
        }
    }
    fn browser_target_for_session(
        &self,
        m: &Attachment,
        session: &ProviderSession,
        pinned_only: bool,
    ) -> Result<(u64, (u32, u32))> {
        let (topology, processes) = self.snapshot(session)?;
        let running = processes
            .iter()
            .filter(|p| {
                p.app != self.terminal_id
                    && p.app != self.desktop_id
                    && self.apps.contains_key(&p.app)
                    && self.can_stream(m, p.app)
            })
            .filter_map(|p| p.size.map(|size| (p.app, size)))
            .collect::<Vec<_>>();
        let desktop_allowed =
            self.desktop_verified.load(Ordering::Acquire) && self.can_stream(m, self.desktop_id);
        let desktop_size = topology
            .displays()
            .first()
            .map(|display| (display.width, display.height));
        let selected = self.selected.load(Ordering::Acquire);
        let preferred = if pinned_only {
            let observed = self.observed.lock().map_err(|_| Unavailable)?;
            let (issuer, target) = observed
                .as_ref()
                .and_then(|o| o.pinned)
                .ok_or(Unavailable)?;
            require(issuer == m.id && (selected == 0 || selected == target))?;
            target
        } else {
            self.browser_app.load(Ordering::Acquire)
        };
        let (resolved, clear_stale) = resolve_browser_target(
            selected,
            preferred,
            self.desktop_id,
            desktop_size,
            desktop_allowed,
            (!pinned_only).then_some(self.initial),
            &running,
        );
        if clear_stale && !pinned_only {
            self.clear_stale_browser_selection(preferred);
        }
        let resolved = resolved.ok_or(Unavailable)?;
        Ok((resolved.app, resolved.size))
    }
    /// Resolve the one application granted by the active presentation, never
    /// an arbitrary first window. Controller requests require the live
    /// controller session; a surviving viewer may continue only an exact
    /// previously pinned source against the current authorized processes.
    fn browser_attach_target(&self, m: &Attachment, control: bool) -> Result<(u64, (u32, u32))> {
        let (session, pinned_only) = match self.controller_session(m) {
            Ok(session) => (session, false),
            Err(_) if control => return Err(Unavailable),
            Err(_) => {
                require(self.valid(m) && self.exact_browser_viewer(m).is_some())?;
                let session = self.observed_session().ok_or(Unavailable)?;
                (session, true)
            }
        };
        self.browser_target_for_session(m, &session, pinned_only)
    }
    fn session(&self, generation: u64) -> Result<ProviderSession> {
        self.observed
            .lock()
            .map_err(|_| Unavailable)?
            .as_ref()
            .filter(|o| o.session.generation == generation)
            .map(|o| o.session.clone())
            .ok_or(Unavailable)
    }
    // Detach advances the attachment generation while the retained worker
    // and its IPC generation stay pinned. Only the newly admitted controller
    // may use that mapping, never a delayed record from the previous visit.
    fn controller_session(&self, m: &Attachment) -> Result<ProviderSession> {
        require(m.role == Role::Control)?;
        self.observed
            .lock()
            .map_err(|_| Unavailable)?
            .as_ref()
            .filter(|o| o.controller == Some(m.id))
            .map(|o| o.session.clone())
            .ok_or(Unavailable)
    }
    fn expected_user(
        &self,
        s: &ProviderSession,
    ) -> Result<butterpollo_win_io::user_folder::ExpectedUser> {
        self.worker.console_user(s).ok_or(Unavailable)
    }
    fn active(&self) -> bool {
        self.host.upgrade().is_some_and(|h| live(&h))
    }
    fn valid(&self, m: &Attachment) -> bool {
        self.host.upgrade().is_some_and(|h| current(&h, m))
    }
    fn rpc(
        &self,
        s: &ProviderSession,
        op: Operation,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Answer> {
        require(&self.session(s.generation)? == s)?;
        let epoch = self.epoch.load(Ordering::Acquire);
        self.worker
            .call(s, op, &|| {
                self.active() && self.epoch.load(Ordering::Acquire) == epoch && allowed()
            })
            .map_err(|_| Unavailable)
    }
    fn rpc_playback(
        &self,
        s: &ProviderSession,
        op: Operation,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Answer> {
        require(&self.session(s.generation)? == s)?;
        let epoch = self.epoch.load(Ordering::Acquire);
        self.worker
            .call_playback(s, op, &|| {
                self.active() && self.epoch.load(Ordering::Acquire) == epoch && allowed()
            })
            .map_err(|_| Unavailable)
    }
    fn clipboard_revision(
        &self,
        s: &ProviderSession,
    ) -> Result<(clipboard::Revision, Option<clipboard::Format>)> {
        let Answer::Revision(n, text) = self.rpc(s, Operation::Clipboard, &|| true)? else {
            return Err(Unavailable);
        };
        Ok((
            clipboard::Revision::new(n.into()).ok_or(Unavailable)?,
            text.map(Into::into),
        ))
    }
    fn snapshot(
        &self,
        s: &ProviderSession,
    ) -> Result<(Topology, Vec<workstation::supervisor::service::Process>)> {
        let Answer::Inventory {
            displays,
            processes,
        } = self.rpc(s, Operation::Inventory, &|| true)?
        else {
            return Err(Unavailable);
        };
        require(
            processes.len() <= self.apps.len() + 1
                && processes.iter().all(|p| {
                    (p.app == self.terminal_id || self.apps.contains_key(&p.app))
                        && p.pid > 0
                        && p.pid != s.identity.worker_pid
                }),
        )?;
        let mut surfaces = std::collections::BTreeMap::new();
        for p in &processes {
            for &id in &p.additional {
                require(
                    self.apps.contains_key(&p.app)
                        && id != 0
                        && id != self.desktop_id
                        && id != self.terminal_id
                        && !self.apps.contains_key(&id)
                        && surfaces.insert(id, p.app).is_none(),
                )?;
            }
        }
        *self.surfaces.lock().map_err(|_| Unavailable)? = surfaces;
        Ok((Topology::decode(&displays).ok_or(Unavailable)?, processes))
    }
    fn release(&self, generation: u64, input: bool, media: bool) -> Result<()> {
        if media {
            // Stopping all media retires every remote sender. Releasing only
            // a departing paired holder's input must leave surviving browser
            // viewers and their shared feed untouched.
            self.epoch.fetch_add(1, Ordering::AcqRel);
            self.browser.interrupt();
            reset_media_routes(
                &self.playback_route,
                &self.microphone_route,
                &self.listening,
            );
        }
        let Ok(session) = self.session(generation) else {
            return Ok(());
        };
        let result = self
            .worker
            .call(&session, Operation::Release { input, media }, &|| true);
        // A terminated worker has no remaining input or capture handles
        // and can never acknowledge Release. Only the original process
        // handle can prove this. The owner still verifies and ends its own
        // desktop, and recovery still checks that Windows removed the child.
        require(
            matches!(result, Ok(Answer::Done))
                || matches!(self.worker.confirm_exit(&session), Ok(true)),
        )
    }
}
const OWNER: &str = "rubylight.windows.child.v1";
fn desktop(generation: u64) -> Mutation {
    Mutation {
        step: Step::Desktop,
        generation,
        owner: OWNER.into(),
        resource: "supervised-child".into(),
        previous: false.into(),
        desired: true.into(),
    }
}
impl Recovery for WindowsServices {
    fn restore_if_owned(&self, m: &Mutation) -> anyhow::Result<Outcome> {
        if m.step == Step::Display {
            return self.restore_display(m);
        }
        ensure!(
            m.generation != 0 && *m == desktop(m.generation),
            "unknown Work ownership"
        );
        // Only SupervisedDesktop::end owns sign-out. After a crash an
        // existing session can never be adopted or ended via a file.
        let now = workstation::inventory()?;
        ensure!(
            now.child_session_id_known && now.child_session_id.is_none(),
            "Work child cleanup needs local confirmation"
        );
        Ok(Outcome::AlreadyReleased)
    }
}
fn windows_capabilities(
    desktop_presentation: bool,
    microphone: bool,
) -> wire::WorkstationCapabilities {
    wire::WorkstationCapabilities {
        wheel_input: true,
        pen_input: true,
        multi_app: true,
        microphone,
        desktop_presentation,
        clipboard_image: true,
        files_download: true,
        file_cancel: true,
        ..Default::default()
    }
}

impl Services for WindowsServices {
    fn capabilities(&self) -> wire::WorkstationCapabilities {
        windows_capabilities(
            self.desktop_verified.load(Ordering::Acquire),
            self.microphone,
        )
    }
    fn playback_available(&self) -> bool {
        self.playback
    }
    fn provisioned(&self) -> Option<(u64, WorkstationProvisioning)> {
        self.policy.lock().ok().map(|p| p.clone())
    }
    fn change_policy(&self, revision: u64, next: WorkstationProvisioning) -> Result<()> {
        let mut policy = self.policy.lock().map_err(|_| Unavailable)?;
        require(revision > policy.0)?;
        *policy = (revision, next);
        *self.uploads.lock().map_err(|_| Unavailable)? = Default::default();
        Ok(())
    }
    fn interrupt(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.listening.store(false, Ordering::Release);
        self.playback_route.store(0, Ordering::Release);
        self.microphone_route.store(0, Ordering::Release);
        self.worker.interrupt();
        let sockets = std::mem::take(&mut *self.sockets.lock().unwrap_or_else(|e| e.into_inner()));
        for stream in sockets.into_iter().filter_map(|s| s.upgrade()) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.browser_live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.browser_viewers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.browser.interrupt();
    }
    fn track_socket(&self, socket: Weak<std::net::TcpStream>) -> bool {
        let Ok(mut sockets) = self.sockets.lock() else {
            return false;
        };
        sockets.retain(|s| s.strong_count() != 0);
        if !self.active() || sockets.len() >= 32 {
            return false;
        }
        sockets.push(socket);
        true
    }
    fn authorize_start(&self, grant: Option<Arc<dyn Fn() -> bool + Send + Sync>>) {
        *self.admission.lock().unwrap_or_else(|e| e.into_inner()) = grant;
    }
    fn security_keys(
        &self,
        session: &ProviderSession,
    ) -> Option<Arc<workstation::webauthn::Bridge>> {
        if !self.active() || self.session(session.generation).ok()?.identity != session.identity {
            return None;
        }
        self.worker.security_keys(session)
    }
    fn approved(&self) -> Option<Approved> {
        self.active().then(|| self.apps.clone())
    }
    fn can_stream(&self, m: &Attachment, id: u64) -> bool {
        if !self.valid(m) {
            return false;
        }
        if id == self.terminal_id {
            return m.role == Role::Control
                && self
                    .host
                    .upgrade()
                    .and_then(|h| credential(&h, m))
                    .is_some_and(|access| {
                        butterpollo_session::workstation::native::CallerGrant::control(&access)
                            .can_use_terminal()
                    });
        }
        let selected = self.selected.load(Ordering::Acquire);
        if id == self.desktop_id {
            return selected == id && self.desktop_verified.load(Ordering::Acquire);
        }
        let app = self
            .surfaces
            .lock()
            .ok()
            .and_then(|pins| pins.get(&id).copied())
            .unwrap_or(id);
        (selected == 0 || selected == app) && self.apps.contains_key(&app)
    }
    fn presentation(&self) -> String {
        match self.selected.load(Ordering::Acquire) {
            0 => "apps".into(),
            id if id == self.desktop_id => "desktop".into(),
            id => format!("app-{id}"),
        }
    }
    fn prepare_presentation(
        &self,
        m: &Attachment,
        scope: &str,
    ) -> Result<super::worker::PreparedPresentation> {
        let session = self.controller_session(m)?;
        let id = match scope {
            "desktop" => {
                require(self.desktop_verified.load(Ordering::Acquire))?;
                require(
                    matches!(self.rpc(&session,Operation::Desktop{app:self.desktop_id,generation:session.generation},&||self.valid(m))?,Answer::Frame(n) if n!=0),
                )?;
                self.desktop_id
            }
            "apps" => 0,
            value => {
                let app = value
                    .strip_prefix("app-")
                    .and_then(|id| id.parse().ok())
                    .ok_or(Unavailable)?;
                require(
                    self.apps.contains_key(&app)
                        && self
                            .snapshot(&session)?
                            .1
                            .iter()
                            .any(|p| p.app == app && p.size.is_some()),
                )?;
                app
            }
        };
        require(self.valid(m))?;
        let target = if id == 0 {
            self.snapshot(&session)?
                .1
                .into_iter()
                .filter(|p| p.size.is_some() && self.apps.contains_key(&p.app))
                .min_by_key(|p| p.app != self.initial)
                .ok_or(Unavailable)?
                .app
        } else {
            id
        };
        let (topology, processes) = self.snapshot(&session)?;
        let size = if target == self.desktop_id {
            let display = topology.displays().first().ok_or(Unavailable)?;
            (display.width, display.height)
        } else {
            processes
                .iter()
                .find(|p| p.app == target)
                .and_then(|p| p.size)
                .ok_or(Unavailable)?
        };
        // Check revision headroom before coordinator commit so commit itself is infallible.
        self.browser_surface
            .read()
            .map_err(|_| Unavailable)?
            .revision
            .checked_add(1)
            .ok_or(Unavailable)?;
        // Switching between two app views does not change the coordinator's
        // Apps/Desktop enum. Fence the old input route in either case.
        require(matches!(
            self.rpc(
                &session,
                Operation::Release {
                    input: true,
                    media: false
                },
                &|| self.valid(m)
            )?,
            Answer::Done
        ))?;
        Ok(super::worker::PreparedPresentation {
            scope: scope.into(),
            selected_id: id,
            browser_app: target,
            surface_size: Some(size),
        })
    }
    fn commit_presentation(&self, prepared: super::worker::PreparedPresentation) {
        if let Some(size) = prepared.surface_size {
            let mut surface = self
                .browser_surface
                .write()
                .unwrap_or_else(|e| e.into_inner());
            surface.revision = surface.revision.saturating_add(1);
            surface.size = size;
        }
        self.browser_app
            .store(prepared.browser_app, Ordering::Release);
        self.selected.store(prepared.selected_id, Ordering::Release);
    }
    fn controller_admitted(&self, s: &ProviderSession, m: &Attachment) {
        if let Ok(mut observed) = self.observed.lock()
            && let Some(o) = observed.as_mut()
            && &o.session == s
            && m.role == Role::Control
        {
            if o.controller != Some(m.id) {
                o.pinned = None;
            }
            o.controller = Some(m.id);
        }
    }
    fn publisher_pinned(&self, owner: &Attachment, ids: &[u64]) {
        let target = pinned_browser_target(
            ids,
            self.selected.load(Ordering::Acquire),
            self.browser_app.load(Ordering::Acquire),
            self.initial,
            |id| {
                id != self.terminal_id
                    && (id == self.desktop_id || self.apps.contains_key(&id))
                    && self.can_stream(owner, id)
            },
        );
        if let Ok(mut observed) = self.observed.lock()
            && let Some(o) = observed.as_mut()
        {
            if o.controller == Some(owner.id) {
                o.pinned = target.map(|id| (owner.id, id));
            } else if o
                .pinned
                .is_some_and(|(original, id)| original == owner.id && !ids.contains(&id))
            {
                // After a disconnect only retire a lost source. Surviving
                // viewers never acquire another app as a fallback.
                o.pinned = None;
            }
        }
    }
    fn observe(&self, s: &ProviderSession) -> Result<IsolationEvidence> {
        let proof = self.worker.observe(s).map_err(|_| Unavailable)?;
        require(proof.session.target == s.identity)?;
        let mut last = self.observed.lock().map_err(|_| Unavailable)?;
        require(last.as_ref().is_none_or(|o| o.session == *s))?;
        let controller = last.as_ref().and_then(|o| o.controller);
        let pinned = last.as_ref().and_then(|o| o.pinned);
        *last = Some(Observation {
            controller,
            pinned,
            session: s.clone(),
            at: Instant::now(),
            audio: (proof.media.audio_lease, proof.device.device_lease),
        });
        Ok(proof)
    }
    fn first_frame(
        &self,
        s: &ProviderSession,
        presentation: PresentationId,
    ) -> Result<ProviderFrame> {
        let grant = self.admission.lock().map_err(|_| Unavailable)?.clone();
        let first = if self.selected.load(Ordering::Acquire) == self.desktop_id {
            Operation::Desktop {
                app: self.desktop_id,
                generation: s.generation,
            }
        } else {
            Operation::First
        };
        let Answer::Frame(sequence) = self.rpc(s, first, &|| {
            self.started.load(Ordering::Acquire) || grant.as_ref().is_some_and(|check| check())
        })?
        else {
            return Err(Unavailable);
        };
        require(sequence != 0)?;
        self.started.store(true, Ordering::Release);
        Ok(ProviderFrame {
            identity: s.identity.clone(),
            presentation,
            sequence,
        })
    }
    fn effects(&self, generation: u64, effects: Effects) -> Result<()> {
        if effects.detach_peripherals || effects.release_input || effects.stop_media {
            self.worker.interrupt_keys();
        }
        if effects.close_channels || effects.stop_media {
            if effects.retires_controller()
                && let Some(o) = self.observed.lock().map_err(|_| Unavailable)?.as_mut()
            {
                o.controller = None;
                if effects.stop_media {
                    o.pinned = None;
                }
            }
            let pending = self
                .uploads
                .lock()
                .map_err(|_| Unavailable)?
                .close_channels(effects);
            if let Ok(session) = self.session(generation) {
                let _ = self
                    .worker
                    .call(&session, Operation::ClearClipboard { pending }, &|| true);
            }
        }
        if effects.release_input
            && effects.clear_frames
            && !effects.stop_media
            && !effects.close_channels
        {
            let session = self.session(generation)?;
            return require(matches!(
                self.worker.call(
                    &session,
                    Operation::Release {
                        input: true,
                        media: false
                    },
                    &|| self.active()
                ),
                Ok(Answer::Done)
            ));
        }
        if effects.release_input || effects.stop_media {
            self.release(generation, effects.release_input, effects.stop_media)?;
        }
        Ok(())
    }
    fn shutdown(&self, generation: u64) -> Result<()> {
        self.interrupt();
        let mut slot = self.observed.lock().map_err(|_| Unavailable)?;
        require(
            slot.as_ref()
                .is_none_or(|o| o.session.generation == generation),
        )?;
        *slot = None;
        self.started.store(false, Ordering::Release);
        self.browser_app.store(0, Ordering::Release);
        *self.browser_surface.write().map_err(|_| Unavailable)? = BrowserSurface::default();
        *self.uploads.lock().map_err(|_| Unavailable)? = Default::default();
        *self.counters.lock().map_err(|_| Unavailable)? = Default::default();
        self.transfers.lock().map_err(|_| Unavailable)?.clear();
        let desktop = self
            .policy
            .lock()
            .map_err(|_| Unavailable)?
            .1
            .presentation_default
            == butterpollo_session::workstation::setup::PresentationMode::Desktop;
        self.selected
            .store(if desktop { self.desktop_id } else { 0 }, Ordering::Release);
        Ok(())
    }
    fn inventory(&self, s: &ProviderSession) -> Result<Inventory> {
        let (topology, processes) = self.snapshot(s)?;
        let mut inv = Inventory {
            displays: topology
                .displays()
                .iter()
                .copied()
                .map(Into::into)
                .collect(),
            ..Inventory::default()
        };
        inv.processes.push(wire::ProcessSummary {
            pid: s.identity.worker_pid,
            created_unix_ms: unix_time(s.identity.worker_created)?,
            kind: wire::ProcessKind::Worker,
        });
        if let Some(p) = processes.iter().find(|p| p.app == self.terminal_id) {
            let created = unix_time(p.created)?;
            inv.terminal = Some(wire::TerminalSummary {
                app_id: p.app,
                since_unix_ms: created,
            });
            inv.processes.push(wire::ProcessSummary {
                pid: p.pid,
                created_unix_ms: created,
                kind: wire::ProcessKind::App,
            });
        }
        let transfers = self.transfers.lock().map_err(|_| Unavailable)?;
        for &id in self.apps.keys() {
            let running = processes.iter().find(|p| p.app == id);
            inv.apps.push(wire::WorkApp {
                app_id: id,
                state: if running.is_some() {
                    wire::AppState::Running
                } else {
                    wire::AppState::Closed
                },
                presentation: running.filter(|p| p.size.is_some()).map(|p| {
                    transfers
                        .get(&id)
                        .filter(|(created, _)| *created == p.created)
                        .map_or(1, |(_, n)| *n)
                }),
            });
            if let Some(p) = running {
                inv.processes.push(wire::ProcessSummary {
                    pid: p.pid,
                    created_unix_ms: unix_time(p.created)?,
                    kind: wire::ProcessKind::App,
                });
            }
        }
        drop(transfers);
        let observed = self.observed.lock().map_err(|_| Unavailable)?;
        let o = observed.as_ref().ok_or(Unavailable)?;
        if self.playback {
            inv.peripherals.push(wire::PeripheralSummary {
                id: o.audio.1,
                class: wire::PeripheralClass::Playback,
                attached: self.listening.load(Ordering::Acquire)
                    && self.playback_route.load(Ordering::Acquire) != 0,
            });
        }
        let stats = self.counters.lock().map_err(|_| Unavailable)?;
        let ms = stats.since.elapsed().as_millis().max(1) as u64;
        inv.telemetry = Some(wire::Telemetry {
            video_rate_millihz: (stats.frames.saturating_mul(1_000_000) / ms) as u32,
            bitrate_kbps: (stats.bytes.saturating_mul(8) / ms) as u32,
            sample_age_ms: o.at.elapsed().as_millis() as u64,
        });
        Ok(inv)
    }
    fn plan(&self, generation: u64, action: &Action) -> Result<Vec<Mutation>> {
        require(generation != 0 && self.active())?;
        if matches!(action, Action::Start) {
            return Ok(vec![desktop(generation)]);
        }
        let session = self.session(generation)?;
        if let Action::Displays(op) = action {
            let (topology, _) = self.snapshot(&session)?;
            return self.plan_display(generation, &topology, op);
        }
        // User-directed close requests are not reversible system mutations.
        // No physical display, audio default or limiter is ever changed.
        Ok(vec![])
    }
    fn execute(
        &self,
        s: &ProviderSession,
        action: &Action,
        allowed: &dyn Fn() -> bool,
    ) -> Result<()> {
        require(allowed())?;
        let (topology, processes) = self.snapshot(s)?;
        let process = match action {
            Action::Manage(wire::ManageOperation::OpenTerminal {}) => {
                require(
                    processes.len() < 16 && !processes.iter().any(|p| p.app == self.terminal_id),
                )?;
                return require(matches!(
                    self.rpc(
                        s,
                        Operation::Terminal {
                            app: self.terminal_id,
                            generation: s.generation
                        },
                        allowed
                    )?,
                    Answer::Done
                ));
            }
            Action::Apps(wire::AppsOperation::Transfer {
                app_id,
                presentation,
            }) => {
                let p = processes
                    .iter()
                    .find(|p| p.app == *app_id && p.size.is_some())
                    .ok_or(Unavailable)?;
                require(*presentation != 0 && self.apps.contains_key(app_id) && allowed())?;
                self.transfers
                    .lock()
                    .map_err(|_| Unavailable)?
                    .insert(*app_id, (p.created, *presentation));
                return Ok(());
            }
            Action::Apps(wire::AppsOperation::CloseWindow { app_id }) => {
                processes.iter().find(|p| p.app == *app_id)
            }
            Action::Manage(wire::ManageOperation::TerminateProcess {
                pid,
                created_unix_ms,
            }) => processes
                .iter()
                .find(|p| p.pid == *pid && unix_time(p.created).ok() == Some(*created_unix_ms)),
            Action::Manage(
                wire::ManageOperation::AttachPeripheral { peripheral }
                | wire::ManageOperation::DetachPeripheral { peripheral },
            ) => {
                let route = self.playback_route.load(Ordering::Acquire);
                require(
                    self.playback
                        && route != 0
                        && self
                            .observed
                            .lock()
                            .map_err(|_| Unavailable)?
                            .as_ref()
                            .is_some_and(|o| o.audio.1 == *peripheral && o.session == *s),
                )?;
                let attach = matches!(
                    action,
                    Action::Manage(wire::ManageOperation::AttachPeripheral { .. })
                );
                require(allowed())?;
                if !attach {
                    self.listening.store(false, Ordering::Release);
                    require(matches!(
                        self.rpc(s, Operation::StopPlayback(route), allowed)?,
                        Answer::Done
                    ))?;
                } else {
                    require(self.playback_route.load(Ordering::Acquire) == route)?;
                    self.listening.store(true, Ordering::Release);
                }
                return Ok(());
            }
            Action::Displays(op) => return self.set_display(s, &topology, op, allowed),
            Action::RestartApps => {
                require(allowed())?;
                self.browser.interrupt();
                return require(matches!(
                    self.rpc(
                        s,
                        Operation::Restart {
                            generation: s.generation
                        },
                        allowed
                    )?,
                    Answer::Done
                ));
            }
            _ => return Err(Unavailable),
        }
        .ok_or(Unavailable)?;
        require(matches!(
            self.rpc(
                s,
                Operation::Close {
                    app: process.app,
                    pid: process.pid,
                    created: process.created,
                    wait: matches!(action, Action::Manage(_)),
                },
                allowed
            )?,
            Answer::Done
        ))
    }
    fn windows(&self, publisher: &Attachment, member: &Attachment) -> Result<Vec<Application>> {
        require(
            publisher.role == Role::Control
                && publisher.generation == member.generation
                && publisher.presentation == member.presentation
                && self.valid(publisher)
                && self.valid(member),
        )?;
        let (_, mut p) = self.snapshot(&self.controller_session(publisher)?)?;
        if self.selected.load(Ordering::Acquire) == self.desktop_id {
            require(self.can_stream(publisher, self.desktop_id))?;
            return Ok(vec![Application {
                id: self.desktop_id,
                reopen: None,
            }]);
        }
        p.retain(|p| {
            p.size.is_some() && self.can_stream(publisher, p.app) && self.can_stream(member, p.app)
        });
        let transfers = self.transfers.lock().map_err(|_| Unavailable)?;
        p.sort_by_key(|p| {
            (
                transfers
                    .get(&p.app)
                    .filter(|(created, _)| *created == p.created)
                    .map_or(1, |(_, n)| *n),
                p.app != self.initial,
                p.app,
            )
        });
        let windows = p
            .into_iter()
            .flat_map(|p| std::iter::once(p.app).chain(p.additional))
            .map(|id| Application { id, reopen: None })
            .collect::<Vec<_>>();
        require(windows.len() <= rubylight_wire::work_video::MAX_TRACKS)?;
        Ok(windows)
    }
    fn emit(
        &self,
        m: &Attachment,
        track: (u64, u64),
        packets: &[Vec<u8>],
        send: &mut dyn FnMut(&[u8]) -> bool,
    ) -> bool {
        let epoch = self.epoch.load(Ordering::Acquire);
        let Some(host) = self.host.upgrade() else {
            return false;
        };
        let attachment_valid = || {
            self.epoch.load(Ordering::Acquire) == epoch
                && current(&host, m)
                && (m.role != Role::Control || self.controller_session(m).is_ok())
        };
        if packets.is_empty() || !attachment_valid() {
            return false;
        }
        let mut bytes = 0;
        let mut record = Vec::with_capacity(32 + packets[0].len());
        for packet in packets {
            if !video_record_into(&mut record, m.generation, track, packet) {
                return false;
            }
            if !attachment_valid() || !send(&record) {
                return false;
            }
            bytes += packet.len() as u64;
        }
        if let Ok(mut stats) = self.counters.lock() {
            stats.frames += 1;
            stats.bytes += bytes;
        }
        true
    }
    fn audio(&self, route: &audio::Route) -> Result<Option<Box<dyn audio::AudioPort>>> {
        let direction = route.direction();
        if (direction == audio::Direction::Playback && !self.playback)
            || (direction == audio::Direction::Microphone && !self.microphone)
        {
            return Ok(None);
        }
        let observed = self.observed.lock().map_err(|_| Unavailable)?;
        require(
            observed
                .as_ref()
                .is_some_and(|o| &o.session == route.session() && o.audio == route.leases()),
        )?;
        let id = rand::random::<u64>().max(1);
        let opened = self.epoch.load(Ordering::Acquire);
        match direction {
            audio::Direction::Playback => {
                require(
                    self.playback_route
                        .compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok(),
                )?;
                self.listening.store(true, Ordering::Release);
                Ok(Some(Box::new(Playback {
                    link: self.worker.clone(),
                    id,
                    active: self.playback_route.clone(),
                    listening: self.listening.clone(),
                    route: route.clone(),
                    epoch: self.epoch.clone(),
                    opened,
                })))
            }
            audio::Direction::Microphone => {
                require(
                    self.microphone_route
                        .compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok(),
                )?;
                Ok(Some(Box::new(Microphone {
                    link: self.worker.clone(),
                    id,
                    active: self.microphone_route.clone(),
                    route: route.clone(),
                    epoch: self.epoch.clone(),
                    opened,
                })))
            }
        }
    }
    fn revision(&self, s: &ProviderSession) -> Result<clipboard::Revision> {
        self.clipboard_revision(s).map(|v| v.0)
    }
    fn clipboard_status(
        &self,
        m: &Attachment,
    ) -> Option<(clipboard::Revision, Option<clipboard::Format>)> {
        self.clipboard_revision(&self.controller_session(m).ok()?)
            .ok()
    }
    fn copy(
        &self,
        s: &ProviderSession,
        revision: clipboard::Revision,
        format: clipboard::Format,
        allowed: &dyn Fn() -> bool,
    ) -> Result<std::result::Result<clipboard::Item, clipboard::Error>> {
        if format == clipboard::Format::Files {
            if !allowed() || self.revision(s)? != revision {
                return Ok(Err(clipboard::Error::Conflict));
            }
            let mut uploads = self.uploads.lock().map_err(|_| Unavailable)?;
            return Ok(uploads
                .take_outbound(revision)
                .ok_or(clipboard::Error::Conflict));
        }
        let op = Operation::Read(
            revision.get().try_into().map_err(|_| Unavailable)?,
            format.into(),
        );
        let Answer::Data(data) = self.rpc(s, op, allowed)? else {
            return Ok(Err(clipboard::Error::Conflict));
        };
        require(data.kind == format.into() && allowed())?;
        Ok(data.into_item().map_err(|_| clipboard::Error::Invalid))
    }
    fn paste(
        &self,
        s: &ProviderSession,
        revision: clipboard::Revision,
        item: clipboard::Item,
        allowed: &dyn Fn() -> bool,
    ) -> Result<std::result::Result<clipboard::Revision, clipboard::Error>> {
        let n = revision.get().try_into().map_err(|_| Unavailable)?;
        let mut item = item;
        let op = Operation::Write(n, Payload::from_item(&mut item).map_err(|_| Unavailable)?);
        let Answer::Revision(now, _) = self.rpc(s, op, allowed)? else {
            return Ok(Err(clipboard::Error::Conflict));
        };
        require(now > n)?;
        self.uploads
            .lock()
            .map_err(|_| Unavailable)?
            .remember(now, &item);
        Ok(Ok(clipboard::Revision::new(now.into()).ok_or(Unavailable)?))
    }
    fn expire_files(&self) {
        if let Ok(mut uploads) = self.uploads.try_lock() {
            uploads.expire(Instant::now());
        }
    }
    fn stage_stat(&self, m: &Attachment, share: u64, entry: u64) -> Result<Option<PinnedSource>> {
        let session = self.controller_session(m)?;
        let expected = self.expected_user(&session)?;
        let (_, policy) = self.provisioned().ok_or(Unavailable)?;
        let selected = self
            .uploads
            .lock()
            .map_err(|_| Unavailable)?
            .stat(m, share, entry)
            .map_err(|_| Unavailable)?;
        let Some((relative, version)) = selected else {
            return Ok(None);
        };
        let root = policy
            .shared_folders
            .iter()
            .find(|f| f.id == share)
            .ok_or(Unavailable)?;
        files::source(root, &relative, entry, version, &expected)
            .map(Some)
            .map_err(|error| {
                warn_file_error("stage_stat", &error);
                Unavailable
            })
    }
    fn stage_clipboard<'a>(
        &'a self,
        m: &'a Attachment,
        revision: clipboard::Revision,
    ) -> Result<FileCompletion<'a>> {
        let session = self.controller_session(m)?;
        let expected = self.expected_user(&session)?;
        let h = self.host.upgrade().ok_or(Unavailable)?;
        let grant = credential(&h, m).ok_or(Unavailable)?;
        let rights =
            butterpollo_session::workstation::native::CallerGrant::control(&grant).as_status();
        require(rights.files_read && rights.clipboard_read)?;
        let (policy_revision, policy) = self.provisioned().ok_or(Unavailable)?;
        let allowed = move || {
            live(&h)
                && credential(&h, m).as_ref() == Some(&grant)
                && self.controller_session(m).is_ok()
                && self.policy.lock().is_ok_and(|p| p.0 == policy_revision)
        };
        let op = Operation::Read(
            revision.get().try_into().map_err(|_| Unavailable)?,
            clipboard::Format::Files.into(),
        );
        let Answer::Data(data) = self.rpc(&session, op, &allowed)? else {
            return Err(Unavailable);
        };
        let paths = data.into_paths().map_err(|_| Unavailable)?;
        let offer = files::Uploads::outbound(paths, &policy, &expected, &allowed)
            .map_err(|_| Unavailable)?;
        Ok(Box::new(move || {
            require(
                allowed()
                    && self.controller_session(m)? == session
                    && self.revision(&session)? == revision,
            )?;
            self.uploads.lock().map_err(|_| Unavailable)?.outbound = Some((revision, offer));
            Ok(())
        }))
    }
    fn browse(
        &self,
        m: &Attachment,
        req: &wire::FilesRequest,
        pin: Option<PinnedSource>,
        revision: u64,
        allowed: &dyn Fn() -> bool,
    ) -> Result<wire::FilesReply> {
        let session = self.controller_session(m)?;
        let expected = self.expected_user(&session)?;
        let policy = self.provisioned().ok_or(Unavailable)?;
        self.uploads
            .lock()
            .map_err(|_| Unavailable)?
            .browse(m, req, revision, &policy, pin, &expected, allowed)
            .map_err(|error| {
                warn_file_error("browse", &error);
                Unavailable
            })
    }
    fn file(
        &self,
        m: &Attachment,
        offer: Option<service::Offer>,
        kind: u8,
        download: bool,
    ) -> Option<FileRequest> {
        let h = self.host.upgrade()?;
        if !self.valid(m) || m.role != Role::Control {
            return None;
        }
        let session = self.controller_session(m).ok()?;
        let expected = self.expected_user(&session).ok()?;
        self.uploads
            .lock()
            .ok()?
            .prepare(&h, m, offer, kind, download, &expected)
    }
    fn file_bound(
        &self,
        m: &Attachment,
        prior: Option<service::Link>,
        link: service::Link,
        lifetime: service::FileLifetime,
    ) -> Result<()> {
        require(
            self.uploads
                .lock()
                .map_err(|_| Unavailable)?
                .bound(m, prior, link, lifetime),
        )
    }
    fn file_cancelled(&self, m: &Attachment, link: service::Link) -> Result<()> {
        self.uploads
            .lock()
            .map_err(|_| Unavailable)?
            .cancel(m, link);
        Ok(())
    }
    fn downloaded(&self, m: &Attachment, link: service::Link) -> Result<()> {
        require(
            self.uploads
                .lock()
                .map_err(|_| Unavailable)?
                .downloaded(m, link),
        )
    }
    fn stage_upload<'a>(
        &'a self,
        m: &'a Attachment,
        link: service::Link,
        file: std::fs::File,
    ) -> Result<FileCompletion<'a>> {
        let h = self.host.upgrade().ok_or(Unavailable)?;
        let session = self.controller_session(m)?;
        let grant = credential(&h, m).ok_or(Unavailable)?;
        let clipboard_write =
            butterpollo_session::workstation::native::CallerGrant::control(&grant)
                .as_status()
                .clipboard_write;
        let revision = self.policy.lock().map_err(|_| Unavailable)?.0;
        let allowed = move || {
            live(&h)
                && grant.allows_upload()
                && credential(&h, m).as_ref() == Some(&grant)
                && self.controller_session(m).is_ok()
                && self.policy.lock().is_ok_and(|p| p.0 == revision)
        };
        let output = self
            .uploads
            .lock()
            .map_err(|_| Unavailable)?
            .take_destination(m, link)
            .map_err(|_| Unavailable)?;
        let staged = output.stage(file, &allowed).map_err(|error| {
            warn_file_error("stage_upload", &error);
            Unavailable
        })?;
        Ok(Box::new(move || {
            require(allowed() && self.controller_session(m)? == session)?;
            let finished = self
                .uploads
                .lock()
                .map_err(|_| Unavailable)?
                .commit(m, link, staged)
                .map_err(|_| Unavailable)?;
            if let Some(files) = finished {
                let authorized = || clipboard_write && allowed();
                let data = Payload::paths(&files.paths).map_err(|_| Unavailable)?;
                match self.rpc(
                    &session,
                    Operation::Write(files.revision, data),
                    &authorized,
                )? {
                    Answer::Revision(now, _) if now > files.revision => files.keep(),
                    Answer::Denied if authorized() => {
                        tracing::info!("Work clipboard changed after file upload");
                        return Err(Unavailable);
                    }
                    _ => return Err(Unavailable),
                }
            }
            Ok(())
        }))
    }
    fn approve_browser(&self, m: &Attachment, visit: u64) -> bool {
        if m.role != Role::Control || !self.valid(m) {
            return false;
        }
        let Some(h) = self.host.upgrade() else {
            return false;
        };
        let idle = h.sessions.try_lock().ok().and_then(|mut s| s.watch_idle());
        let Some(idle) = idle else { return false };
        let mark = self.epoch.load(Ordering::Acquire);
        let epoch = self.epoch.clone();
        let allowed = butterpollo_session::workstation::provider::approval::confirm_browser(
            move || idle.current() && live(&h) && epoch.load(Ordering::Acquire) == mark,
            |request| workstation::approval::show(request).is_ok(),
        );
        if !allowed || !self.valid(m) {
            return false;
        }
        let Some(access) = self.host.upgrade().and_then(|h| credential(&h, m)) else {
            return false;
        };
        self.decision.lock().is_ok_and(|mut slot| {
            if mark != self.epoch.load(Ordering::Acquire)
                || slot.as_ref().is_some_and(|d| d.epoch == mark)
            {
                return false;
            }
            *slot = Some(BrowserDecision {
                owner: m.clone(),
                visit,
                generation: m.generation,
                epoch: mark,
                access,
            });
            true
        })
    }
    fn rebind_browser_control(&self, old: &Attachment, new: &Attachment, visit: u64) -> bool {
        if old.id == new.id
            || new.role != Role::Control
            || new.device != old.device
            || new.path != old.path
            || new.presentation != old.presentation
            || new.generation < old.generation
            || !self.valid(new)
        {
            return false;
        }
        let Some(h) = self.host.upgrade() else {
            return false;
        };
        let Some(access) = credential(&h, new) else {
            return false;
        };
        let mark = self.epoch.load(Ordering::Acquire);
        self.decision.lock().is_ok_and(|mut slot| {
            let Some(decision) = slot.as_mut() else {
                return false;
            };
            if decision.epoch != mark
                || decision.owner != *old
                || decision.visit != visit
                || decision.generation != old.generation
                || !decision.access.same_grant(&access)
            {
                return false;
            }
            decision.owner = new.clone();
            decision.generation = new.generation;
            true
        })
    }
    fn browser_control(&self, m: &Attachment, visit: u64) -> bool {
        if !self.valid(m) {
            return false;
        }
        let Some(h) = self.host.upgrade() else {
            return false;
        };
        let Some(access) = credential(&h, m) else {
            return false;
        };
        self.decision.lock().is_ok_and(|d| {
            d.as_ref().is_some_and(|decision| {
                decision.owner == *m
                    && decision.visit == visit
                    && decision.generation == m.generation
                    && decision.epoch == self.epoch.load(Ordering::Acquire)
                    && decision.access.same_grant(&access)
            })
        })
    }
    fn browser_driver_claim(&self, owner: &Attachment) -> BrowserDriverClaim {
        self.browser_drivers
            .lock()
            .map_or(BrowserDriverClaim::Busy, |mut book| book.claim(owner.id))
    }
    fn browser_driver_release(&self, owner: &Attachment, token: u64) {
        if let Ok(mut book) = self.browser_drivers.lock() {
            book.release(owner.id, token);
        }
    }
    fn browser_driver_request_stop(&self, owner: &Attachment, token: u64) -> bool {
        self.browser_drivers
            .lock()
            .is_ok_and(|mut book| book.request_stop(owner.id, token))
    }
    fn browser_driver_active(&self, owner: &Attachment) -> bool {
        self.browser_drivers
            .lock()
            .is_ok_and(|book| book.capture_busy(owner.id))
    }
    fn browser_driver_stop_requested(&self, owner: &Attachment, token: u64) -> bool {
        self.browser_drivers
            .lock()
            .is_ok_and(|book| book.stop_requested(owner.id, token))
    }
    fn browser_driver_finish(&self, owner: &Attachment, token: u64) -> bool {
        let Ok(mut book) = self.browser_drivers.lock() else {
            return true;
        };
        let Some(slot) = book.drivers.get(&owner.id).copied() else {
            return true;
        };
        if slot.token != token {
            return true;
        }
        let native = book.natives.contains(&owner.id);
        if should_release_browser_driver(
            slot.stop,
            native,
            self.browser.pending(owner),
            self.exact_browser_viewer(owner).is_some(),
        ) {
            // Keep the slot in the closing state until the caller drops the
            // feed/source and then releases this exact token. A concurrent
            // work-attach sees Stopping and retries after the source is gone.
            book.request_stop(owner.id, token);
            return true;
        }
        false
    }
    fn browser_publisher_begin(&self, owner: &Attachment) -> bool {
        self.browser_drivers
            .lock()
            .is_ok_and(|mut book| book.publisher_begin(owner.id))
    }
    fn browser_publisher_end(&self, owner: &Attachment) {
        if let Ok(mut book) = self.browser_drivers.lock() {
            book.publisher_end(owner.id);
        }
    }
    fn browser_publisher_handoff(&self, owner: &Attachment) -> Option<u64> {
        self.browser_drivers
            .lock()
            .ok()?
            .publisher_handoff(owner.id)
    }
    fn close_browser_member(&self, owner: &Attachment) {
        for visit in self.browser.close_member(owner) {
            self.close_browser(visit);
        }
    }
    fn signal(
        self: Arc<Self>,
        m: &Attachment,
        visit: u64,
        control: bool,
        current: Arc<dyn Fn() -> bool + Send + Sync>,
        message: &Value,
        activity: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Option<Value>> {
        require(current() && self.valid(m) && (!control || self.browser_control(m, visit)))?;
        let route = if control {
            Some(self.controller_session(m)?)
        } else {
            self.controller_session(m).ok()
        };
        let target = if message["type"] == "work-attach" {
            Some(self.browser_attach_target(m, control)?)
        } else {
            None
        };
        let epoch = self.epoch.clone();
        let mark = epoch.load(Ordering::Acquire);
        let h = self.host.clone();
        let was_new = self
            .browser_live
            .lock()
            .map_err(|_| Unavailable)?
            .insert(visit);
        if let Some((app, size)) = target {
            let mut surface = self.browser_surface.write().map_err(|_| Unavailable)?;
            if self.browser_app.load(Ordering::Acquire) != app || surface.size != size {
                surface.revision = surface.revision.checked_add(1).ok_or(Unavailable)?;
                surface.size = size;
                self.browser_app.store(app, Ordering::Release);
            }
        }
        let connected = Arc::new(AtomicBool::new(true));
        let flag = connected.clone();
        let live_visits = self.browser_live.clone();
        let weak_control = Arc::downgrade(&self);
        let control_member = m.clone();
        let valid = Arc::new(move || {
            flag.load(Ordering::Acquire)
                && epoch.load(Ordering::Acquire) == mark
                && current()
                && h.upgrade().is_some_and(|h| live(&h))
                && live_visits
                    .lock()
                    .is_ok_and(|visits| visits.contains(&visit))
                && (!control
                    || weak_control
                        .upgrade()
                        .is_some_and(|provider| provider.browser_control(&control_member, visit)))
        });
        let link = self.worker.clone();
        let release_route = route.clone();
        let release = Arc::new(move || {
            if control && let Some(route) = &release_route {
                let _ = link.call(route, Operation::ReleaseBrowser(visit), &|| true);
            }
        });
        let allowed = valid.clone();
        let worker = self.worker.clone();
        let weak = Arc::downgrade(&self);
        let input_route = route.clone();
        let input = Arc::new(move |event: Event, wheel| {
            if !control || !allowed() {
                return false;
            }
            let Some(session) = &input_route else {
                return false;
            };
            let Some(provider) = weak.upgrade() else {
                return false;
            };
            let Some(app) = provider.browser_target() else {
                return false;
            };
            let Ok(event) = event.encode() else {
                return false;
            };
            let delivered = matches!(
                worker.call(
                    session,
                    Operation::Browser {
                        visit,
                        app,
                        event,
                        wheel
                    },
                    &*allowed
                ),
                Ok(Answer::Done)
            );
            if delivered {
                activity();
            }
            delivered
        });
        let result = self.browser.signal(
            visit,
            BrowserSession {
                access: control.then(|| BrowserAccess::new(&self, m, visit, valid.clone())),
                member: m.clone(),
                control,
                current: valid,
                input,
                surface: self.browser_surface.clone(),
                connected,
                release,
            },
            message,
        );
        if result.is_err()
            && was_new
            && let Ok(mut visits) = self.browser_live.lock()
        {
            visits.remove(&visit);
        }
        result.map_err(|_| Unavailable)
    }
    fn browser_viewer_attach(&self, issuer: &Attachment, member: &Attachment) {
        if valid_browser_viewer(issuer, member)
            && let Ok(mut viewers) = self.browser_viewers.lock()
        {
            viewers.insert(issuer.id, (issuer.clone(), member.clone()));
        }
    }
    fn browser_viewer_detach(&self, member: &Attachment) {
        if let Ok(mut viewers) = self.browser_viewers.lock() {
            detach_browser_viewer_entry(&mut viewers, member);
        }
    }
    fn browser_viewer_member(&self, issuer: &Attachment) -> Option<Attachment> {
        self.exact_browser_viewer(issuer)
    }
    fn browser_video_app(&self) -> Option<u64> {
        self.browser_target()
    }
    fn browser_source(
        &self,
        owner: &Attachment,
        viewer: Option<&Attachment>,
    ) -> Result<Application> {
        let (session, pinned_only) = match self.controller_session(owner) {
            Ok(session) => (session, false),
            Err(_) => {
                require(owner.role == Role::Control && self.valid(owner))?;
                let viewer = viewer.ok_or(Unavailable)?;
                let expected = self.exact_browser_viewer(owner).ok_or(Unavailable)?;
                require(&expected == viewer)?;
                let session = self.observed_session().ok_or(Unavailable)?;
                (session, true)
            }
        };
        if let Some(viewer) = viewer {
            require(self.exact_browser_viewer(owner).as_ref() == Some(viewer))?;
        }
        let (app, _) = self.browser_target_for_session(owner, &session, pinned_only)?;
        Ok(Application {
            id: app,
            reopen: None,
        })
    }
    fn browser_video(&self, m: &Attachment, app: u64, unit: &AccessUnit) -> bool {
        if self.browser_target() != Some(app) {
            return false;
        }
        let issuer = self
            .browser_viewers
            .lock()
            .ok()
            .and_then(|viewers| {
                viewers
                    .values()
                    .find(|(stored, member)| member == m && valid_browser_viewer(stored, member))
                    .map(|(issuer, _)| issuer.clone())
            })
            .unwrap_or_else(|| m.clone());
        self.can_stream(&issuer, app) && self.browser.video(&issuer, unit)
    }
    fn browser_alive(&self, visit: u64) -> bool {
        self.browser.alive(visit)
    }
    fn browser_pending(&self, m: &Attachment) -> bool {
        self.browser.pending(m)
    }
    fn browser_pending_visits(&self, m: &Attachment) -> Vec<u64> {
        self.browser.pending_visits(m)
    }
    fn close_browser(&self, visit: u64) {
        if let Ok(mut visits) = self.browser_live.lock() {
            visits.remove(&visit);
        }
        self.browser.close(visit);
        let cleared_playback =
            reset_playback_route_for_visit(&self.playback_route, &self.listening, visit);
        let decision = if let Ok(mut slot) = self.decision.lock() {
            if slot
                .as_ref()
                .is_some_and(|decision| decision.visit == visit)
            {
                slot.take()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(decision) = decision
            && let Some(s) = self
                .controller_session(&decision.owner)
                .ok()
                .or_else(|| self.observed_session())
        {
            if cleared_playback {
                let _ = self
                    .worker
                    .call_playback(&s, Operation::StopPlayback(visit), &|| true);
            }
            let _ = self
                .worker
                .call(&s, Operation::ReleaseBrowser(visit), &|| true);
        }
    }
}

fn reset_media_routes(
    playback_route: &AtomicU64,
    microphone_route: &AtomicU64,
    listening: &AtomicBool,
) {
    listening.store(false, Ordering::Release);
    playback_route.store(0, Ordering::Release);
    microphone_route.store(0, Ordering::Release);
}

fn reset_playback_route_for_visit(
    playback_route: &AtomicU64,
    listening: &AtomicBool,
    visit: u64,
) -> bool {
    let cleared = playback_route
        .compare_exchange(visit, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok();
    if cleared {
        listening.store(false, Ordering::Release);
    }
    cleared
}

fn blocks_from_packets(
    start: Instant,
    packets: Vec<workstation::supervisor::service::PlaybackPacket>,
) -> Result<Vec<audio::PlaybackBlock>> {
    packets
        .into_iter()
        .map(|packet| {
            let captured = start
                .checked_sub(Duration::from_micros(packet.age_us.into()))
                .ok_or(Unavailable)?;
            let block = audio::Block::new(audio::Direction::Playback, &packet.samples);
            Ok(audio::PlaybackBlock {
                captured,
                block: block.map_err(|_| Unavailable)?,
            })
        })
        .collect()
}

struct Playback {
    active: Arc<AtomicU64>,
    listening: Arc<AtomicBool>,
    link: WorkerLink,
    id: u64,
    route: audio::Route,
    epoch: Arc<AtomicU64>,
    opened: u64,
}
impl audio::AudioPort for Playback {
    fn recheck(&self) -> Result<&audio::Route> {
        require(
            self.epoch.load(Ordering::Acquire) == self.opened
                && self.active.load(Ordering::Acquire) == self.id,
        )?;
        Ok(&self.route)
    }
    fn playback(
        &mut self,
        limit: usize,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Vec<audio::PlaybackBlock>> {
        self.recheck()?;
        require((1..=audio::MAX_PLAYBACK_BLOCKS).contains(&limit))?;
        if !self.listening.load(Ordering::Acquire) {
            return Ok(Vec::new());
        }
        let start = Instant::now();
        let op = Operation::Playback {
            route: self.id,
            limit: limit as u8,
        };
        let answer = self.link.call_playback(self.route.session(), op, &|| {
            allowed() && self.listening.load(Ordering::Acquire) && self.recheck().is_ok()
        });
        let batch = match answer {
            Ok(Answer::Audio(batch)) => batch,
            Ok(_) | Err(_) => {
                // A concurrent route stop/detach leaves the original route
                // identity intact but silences it; an epoch/port loss does not.
                if !self.listening.load(Ordering::Acquire) && self.recheck().is_ok() {
                    return Ok(Vec::new());
                }
                return Err(Unavailable);
            }
        };
        require(batch.len() <= limit)?;
        blocks_from_packets(start, batch)
    }
    fn microphone(&mut self, _: &audio::Block, _: Instant, _: &dyn Fn() -> bool) -> Result<()> {
        Err(Unavailable)
    }
}
impl Drop for Playback {
    fn drop(&mut self) {
        if self
            .active
            .compare_exchange(self.id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.listening.store(false, Ordering::Release);
        }
        let _ = self.link.call_playback(
            self.route.session(),
            Operation::StopPlayback(self.id),
            &|| true,
        );
    }
}

struct Microphone {
    link: WorkerLink,
    id: u64,
    active: Arc<AtomicU64>,
    route: audio::Route,
    epoch: Arc<AtomicU64>,
    opened: u64,
}
impl audio::AudioPort for Microphone {
    fn recheck(&self) -> Result<&audio::Route> {
        require(
            self.epoch.load(Ordering::Acquire) == self.opened
                && self.active.load(Ordering::Acquire) == self.id,
        )?;
        Ok(&self.route)
    }
    fn playback(&mut self, _: usize, _: &dyn Fn() -> bool) -> Result<Vec<audio::PlaybackBlock>> {
        Err(Unavailable)
    }
    fn microphone(
        &mut self,
        block: &audio::Block,
        started: Instant,
        allowed: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.recheck()?;
        if block.direction() != audio::Direction::Microphone {
            return Err(Unavailable);
        }
        if !allowed() {
            return Ok(());
        }
        let _ = self
            .link
            .call_microphone(self.route.session(), block.samples(), started, &|| {
                allowed() && self.recheck().is_ok()
            })
            .map_err(|_| Unavailable)?;
        Ok(())
    }
}
impl Drop for Microphone {
    fn drop(&mut self) {
        let _ = self
            .active
            .compare_exchange(self.id, 0, Ordering::AcqRel, Ordering::Acquire);
        let _ = self
            .link
            .call_microphone(self.route.session(), &[], Instant::now(), &|| true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_packets_keep_the_original_capture_age_without_refreshing() {
        let start = Instant::now();
        let packet = |age_us| workstation::supervisor::service::PlaybackPacket {
            age_us,
            samples: vec![1234; audio::Direction::Playback.samples()],
        };
        let blocks = blocks_from_packets(start, vec![packet(20_000), packet(5_000)]).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].captured, start - Duration::from_micros(20_000));
        assert_eq!(blocks[1].captured, start - Duration::from_micros(5_000));
        assert_eq!(
            blocks[0].block.samples(),
            &[1234; audio::Direction::Playback.samples()]
        );
        assert!(blocks[0].captured.elapsed() >= Duration::from_micros(20_000));
    }

    #[test]
    fn windows_services_advertises_native_pen_input_capability() {
        let apps_only = windows_capabilities(false, false);
        assert!(apps_only.pen_input);
        assert!(apps_only.wheel_input);
        assert!(apps_only.multi_app);
        assert!(!apps_only.microphone);
        assert!(!apps_only.desktop_presentation);

        let with_desktop_and_mic = windows_capabilities(true, true);
        assert!(with_desktop_and_mic.pen_input);
        assert!(with_desktop_and_mic.microphone);
        assert!(with_desktop_and_mic.desktop_presentation);
    }

    #[test]
    fn browser_driver_claim_is_exclusive_and_released_only_by_same_token() {
        let mut book = BrowserDriverBook::<u64>::default();
        let BrowserDriverClaim::Claimed(first) = book.claim(7) else {
            panic!("first claim");
        };
        assert_eq!(book.claim(7), BrowserDriverClaim::Busy);
        assert_eq!(book.claim(8), BrowserDriverClaim::Stopping);
        assert!(!book.release(7, first + 1));
        assert!(book.capture_busy(7));
        assert!(book.release(7, first));
        let BrowserDriverClaim::Claimed(other) = book.claim(8) else {
            panic!("second owner");
        };
        assert!(!book.release(7, other));
        assert!(!book.release(7, first));
        assert!(book.capture_busy(7));
        assert!(book.capture_busy(8));
        assert!(book.release(8, other));
        assert_eq!(book.claim(7).token_if_claimed(), Some(first + 2));
    }

    trait ClaimToken {
        fn token_if_claimed(self) -> Option<u64>;
    }
    impl ClaimToken for BrowserDriverClaim {
        fn token_if_claimed(self) -> Option<u64> {
            match self {
                BrowserDriverClaim::Claimed(token) => Some(token),
                _ => None,
            }
        }
    }

    #[test]
    fn browser_driver_stop_targets_only_the_exact_current_token() {
        let mut book = BrowserDriverBook::<u64>::default();
        let BrowserDriverClaim::Claimed(first) = book.claim(7) else {
            panic!("claim");
        };
        assert!(book.request_stop(7, first));
        assert!(book.stop_requested(7, first));
        assert!(!book.stop_requested(7, first + 1));
        assert!(!book.stop_requested(8, first));
        assert_eq!(book.claim(7), BrowserDriverClaim::Stopping);
        assert!(book.release(7, first));
        let BrowserDriverClaim::Claimed(replacement) = book.claim(7) else {
            panic!("replacement");
        };
        assert_ne!(replacement, first);
        assert!(!book.request_stop(7, first));
        assert!(!book.stop_requested(7, replacement));
        assert!(!book.request_stop(99, replacement));
    }

    #[test]
    fn new_controller_waits_for_the_previous_capture_even_after_attachment_rotation() {
        let mut book = BrowserDriverBook::<u64>::default();
        book.publisher_begin(7);
        assert_eq!(book.claim(8), BrowserDriverClaim::Stopping);
        book.publisher_begin(8);
        assert!(book.capture_busy(8));
        assert_eq!(book.publisher_handoff(7), None);
        assert!(book.capture_busy(8));
        book.publisher_end(7);
        assert!(!book.capture_busy(8));
        let token = book.publisher_handoff(8).unwrap();
        book.publisher_begin(9);
        assert!(book.stop_requested(8, token));
        assert!(book.capture_busy(9));
        assert!(!book.release(9, token));
        assert!(book.release(8, token));
        assert!(!book.capture_busy(9));
        assert_eq!(book.publisher_handoff(8), None);
        assert_eq!(book.claim(9), BrowserDriverClaim::Native);
    }

    #[test]
    fn browser_driver_handover_and_native_owner_are_atomic() {
        let mut book = BrowserDriverBook::<u64>::default();
        let BrowserDriverClaim::Claimed(first) = book.claim(7) else {
            panic!("claim");
        };
        assert!(book.publisher_begin(7));
        assert!(!book.publisher_begin(7));
        assert!(book.stop_requested(7, first));
        // While native serve owns the publisher, work-attach cannot open a
        // second capture path.
        assert_eq!(book.claim(7), BrowserDriverClaim::Native);
        assert!(book.release(7, first));
        assert_eq!(book.claim(7), BrowserDriverClaim::Native);
        // Handoff atomically releases the native marker into one continuation
        // claim; a second handoff cannot duplicate it.
        let token = book.publisher_handoff(7).expect("handoff claim");
        assert_eq!(book.claim(7), BrowserDriverClaim::Busy);
        book.publisher_begin(7);
        assert_eq!(book.publisher_handoff(7), None);
        assert!(book.release(7, token));
        // A stale release cannot remove the replacement claim.
        book.publisher_end(7);
        let BrowserDriverClaim::Claimed(replacement) = book.claim(7) else {
            panic!("replacement");
        };
        assert!(!book.release(7, token));
        assert!(book.release(7, replacement));
    }

    #[test]
    fn browser_followup_pins_only_an_authorized_source_in_the_bound_layout() {
        let allowed = |id| matches!(id, 10 | 20 | 999);
        let bound = [4, 20, 10, 5];
        assert_eq!(pinned_browser_target(&bound, 0, 0, 20, allowed), Some(20));
        assert_eq!(pinned_browser_target(&bound, 0, 10, 20, allowed), Some(10));
        assert_eq!(pinned_browser_target(&bound, 20, 10, 10, allowed), Some(20));
        assert_eq!(pinned_browser_target(&bound, 999, 10, 20, allowed), None);
        assert_eq!(
            pinned_browser_target(&[999], 999, 10, 20, allowed),
            Some(999)
        );
        assert_eq!(pinned_browser_target(&[4, 5], 0, 4, 5, allowed), None);
        assert_eq!(pinned_browser_target(&bound, 4, 10, 20, allowed), None);
        assert_eq!(pinned_browser_target(&[], 0, 10, 20, allowed), None);
    }

    #[test]
    fn browser_driver_finish_keeps_slot_for_racing_join_or_surviving_viewer() {
        assert!(should_release_browser_driver(false, false, false, false));
        assert!(!should_release_browser_driver(false, false, true, false));
        assert!(!should_release_browser_driver(false, false, false, true));
        assert!(should_release_browser_driver(true, false, true, true));
        assert!(should_release_browser_driver(false, true, true, true));
    }

    #[test]
    fn browser_target_uses_current_authorized_process_geometry() {
        let running = [(10, (640, 480)), (20, (1280, 720))];
        let (target, clear) =
            resolve_browser_target(0, 10, 999, Some((1920, 1080)), true, Some(20), &running);
        assert_eq!(
            target,
            Some(ResolvedBrowserTarget {
                app: 10,
                size: (640, 480)
            })
        );
        assert!(!clear);
        // Stale cached target is cleared and only a current running authorized
        // process may replace it in the apps presentation.
        let running = [(20, (1280, 720)), (30, (800, 600))];
        let (target, clear) =
            resolve_browser_target(0, 10, 999, Some((1920, 1080)), true, Some(20), &running);
        assert_eq!(
            target,
            Some(ResolvedBrowserTarget {
                app: 20,
                size: (1280, 720)
            })
        );
        assert!(clear);
    }

    #[test]
    fn browser_target_explicit_missing_target_fails_closed_without_fallback() {
        let running = [(20, (1280, 720))];
        let (target, clear) =
            resolve_browser_target(10, 10, 999, Some((1920, 1080)), true, Some(20), &running);
        assert_eq!(target, None);
        assert!(clear);
        // Desktop is explicit too: missing verified geometry never falls back.
        let (target, _) = resolve_browser_target(999, 10, 999, None, true, Some(20), &running);
        assert_eq!(target, None);
        let (target, _) =
            resolve_browser_target(999, 10, 999, Some((1920, 1080)), false, Some(20), &running);
        assert_eq!(target, None);
    }

    #[test]
    fn browser_target_surviving_viewer_requires_previously_pinned_source() {
        let running = [(20, (1280, 720))];
        let (target, clear) =
            resolve_browser_target(0, 10, 999, Some((1920, 1080)), true, None, &running);
        assert_eq!(target, None);
        assert!(clear);
        // Never publishes a new default source for a surviving viewer.
        let (target, clear) =
            resolve_browser_target(0, 0, 999, Some((1920, 1080)), true, None, &running);
        assert_eq!(target, None);
        assert!(!clear);
        // A still-running pinned source keeps its current geometry.
        let running = [(10, (1024, 600))];
        let (target, clear) =
            resolve_browser_target(0, 10, 999, Some((1920, 1080)), true, None, &running);
        assert_eq!(
            target,
            Some(ResolvedBrowserTarget {
                app: 10,
                size: (1024, 600)
            })
        );
        assert!(!clear);
    }

    #[test]
    fn browser_viewer_detach_matches_exact_attachment_only() {
        let mut viewers = std::collections::BTreeMap::new();
        viewers.insert(1u64, (10u64, 11u64));
        viewers.insert(2u64, (12u64, 13u64));
        // Stale/replacement value does not detach the exact stored viewer.
        detach_browser_viewer_entry(&mut viewers, &99u64);
        assert_eq!(viewers.len(), 2);
        detach_browser_viewer_entry(&mut viewers, &11u64);
        assert!(!viewers.contains_key(&1));
        assert_eq!(viewers.get(&2), Some(&(12u64, 13u64)));
    }

    #[test]
    fn media_release_and_browser_close_reset_playback_route_safely() {
        let playback_route = AtomicU64::new(42);
        let microphone_route = AtomicU64::new(77);
        let listening = AtomicBool::new(true);

        // Closing an unrelated browser visit must leave the active playback route intact.
        assert!(!reset_playback_route_for_visit(
            &playback_route,
            &listening,
            99
        ));
        assert_eq!(playback_route.load(Ordering::Acquire), 42);
        assert!(listening.load(Ordering::Acquire));

        // Closing the owning browser visit resets playback_route to 0 and clears listening.
        assert!(reset_playback_route_for_visit(
            &playback_route,
            &listening,
            42
        ));
        assert_eq!(playback_route.load(Ordering::Acquire), 0);
        assert!(!listening.load(Ordering::Acquire));
        assert_eq!(microphone_route.load(Ordering::Acquire), 77);

        // Media release resets playback, microphone, and listening unconditionally.
        playback_route.store(55, Ordering::Release);
        listening.store(true, Ordering::Release);
        reset_media_routes(&playback_route, &microphone_route, &listening);
        assert_eq!(playback_route.load(Ordering::Acquire), 0);
        assert_eq!(microphone_route.load(Ordering::Acquire), 0);
        assert!(!listening.load(Ordering::Acquire));
    }
}
