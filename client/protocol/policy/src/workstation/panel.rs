//! Nightjar workspace actions shared by desktop and Android. The view and
//! UI events contain no attachment tokens, process IDs, or reopen references.
//! Only a presented, live Work controller can access the underlying catalog.

use super::{
    FrameStamp, WorkSession,
    catalog::{Catalog, Error, Restore, RestoreMode},
};
use crate::http;
use rubylight_native_api::{
    error::ErrorCode,
    workspace::{Application, Layout, Template, Workspace},
    workstation_workspaces::{Entry, MAX_WORKSPACES, Operation, Request, Response},
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

mod autosave;
pub use autosave::AutosaveTicket;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    Loading,
    Saving,
    Retry,
    Conflict,
    Failed,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub key: String,
    pub autosave: bool,
    pub name: String,
    pub template: Template,
    pub apps: u32,
    pub displays: u32,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct View {
    pub version: String,
    pub state: State,
    pub can_save: bool,
    pub can_update: bool,
    pub can_restore: bool,
    pub entries: Vec<Item>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub version: String,
    pub action: Intent,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Intent {
    Refresh {},
    Retry {},
    Save { name: String, template: Template },
    Rename { key: String, name: String },
    Update { key: String },
    Autosave { key: String, enabled: bool },
    Delete { key: String },
    Restore { key: String },
}

/// Local scene from the authenticated Work attachment. Callers must never
/// substitute the physical desktop or a list of arbitrary executable paths.
#[derive(Clone, PartialEq, Eq)]
pub struct Scene {
    pub applications: Vec<Application>,
    pub layout: Layout,
}

impl Scene {
    // Two entries can use the same application with different documents.
    // The host checks approved references again when opening an application.
    fn matches_documents(&self, entry: &Entry) -> bool {
        self.applications.iter().all(|live| {
            entry
                .workspace
                .applications
                .iter()
                .all(|saved| live.id != saved.id || live.reopen == saved.reopen)
        })
    }

    fn placements(&self, entry: &Entry) -> Option<Layout> {
        if !self.matches_documents(entry) {
            return None;
        }
        let mut layout = self.layout.clone();
        layout.windows.retain(|p| {
            entry
                .workspace
                .applications
                .iter()
                .any(|app| app.id == p.app_id)
        });
        if let Some(previous) = &entry.layout
            && previous
                .windows
                .iter()
                .any(|old| !layout.windows.iter().any(|p| p.app_id == old.app_id))
        {
            return None;
        }
        Some(layout)
    }
}

pub enum Effect {
    Send(Attempt),
    Unchanged,
}

/// Each retry gets a distinct local attempt while retaining the original
/// host request ID and exact body. A late completion cannot consume a retry.
#[derive(Clone)]
pub struct Attempt {
    sequence: u64,
    request: Request,
    automatic: Option<AutosaveTicket>,
}

impl Attempt {
    pub fn request(&self) -> &Request {
        &self.request
    }
}

// Local UI versions are process-wide so events from a destroyed view cannot
// operate on another host that happens to have the same catalog revision.
fn next_version() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Identifies the single paired transport for this catalog, even if a new
/// controller starts at the same host generation and selection revision.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BindingId(u64);

pub(super) struct Panel {
    binding: Option<BindingId>,
    confirming: Option<(u64, Entry)>,
    confirmed: Option<u64>,
    version: u64,
    state: State,
    attempt: Option<u64>,
    scene: Option<Scene>,
    scene_floor: u64,
    pub(super) autosave: Option<autosave::Selection>,
}

impl Panel {
    pub(super) fn new() -> Self {
        Self {
            binding: None,
            confirming: None,
            confirmed: None,
            version: next_version(),
            state: State::Loading,
            attempt: None,
            scene: None,
            scene_floor: 0,
            autosave: None,
        }
    }

    fn set(&mut self, state: State) {
        if matches!(state, State::Failed | State::Retry | State::Conflict) {
            self.autosave = None;
        }
        self.confirming = None;
        self.confirmed = None;
        self.version = next_version();
        self.state = state;
        self.attempt = None;
    }
    pub(super) fn started(&mut self, operation: &Operation) {
        self.set(if matches!(operation, Operation::List {}) {
            State::Loading
        } else {
            State::Saving
        });
    }
    pub(super) fn ready(&mut self) {
        self.set(State::Ready)
    }
    pub(super) fn failed(&mut self) {
        self.set(State::Failed)
    }
    pub(super) fn refused(&mut self, code: ErrorCode) {
        self.set(
            if matches!(code, ErrorCode::RevisionConflict | ErrorCode::NotFound) {
                State::Conflict
            } else {
                State::Failed
            },
        );
    }
    fn send(&mut self, request: Request) -> Effect {
        // A new operation started in Catalog::start. Retries reuse its
        // original body but require a new local attempt.
        if self.state == State::Retry {
            self.started(&request.operation);
        }
        self.attempt = Some(self.version);
        Effect::Send(Attempt {
            sequence: self.version,
            request,
            automatic: None,
        })
    }
    pub(super) fn retire_scene(&mut self) {
        self.confirming = None;
        self.confirmed = None;
        self.scene = None;
        self.version = next_version();
    }
    fn scene(&self) -> Result<&Scene, Error> {
        self.scene.as_ref().ok_or(Error::Unavailable)
    }
}

impl Catalog {
    fn view(&self) -> View {
        let panel = &self.panel;
        let entries: Vec<_> = if panel.state == State::Ready {
            self.entries()
                .unwrap_or_default()
                .iter()
                .map(|e| Item {
                    key: e.id.to_string(),
                    autosave: panel.autosave.as_ref().is_some_and(|a| a.id == e.id),
                    name: e.workspace.name.clone(),
                    template: e.workspace.template,
                    apps: e.workspace.applications.len() as u32,
                    displays: e
                        .layout
                        .as_ref()
                        .map_or(0, |layout| layout.displays.len() as u32),
                })
                .collect()
        } else {
            Vec::new()
        };
        let live = panel.state == State::Ready && panel.scene.is_some();
        View {
            version: panel.version.to_string(),
            state: panel.state,
            can_save: live && entries.len() < MAX_WORKSPACES,
            can_update: live && !entries.is_empty(),
            can_restore: live && !entries.is_empty(),
            entries,
        }
    }

    fn key(&self, key: &str) -> Result<u64, Error> {
        self.entries()?
            .iter()
            .find(|e| e.id.to_string() == key)
            .map(|e| e.id)
            .ok_or(Error::Missing)
    }

    fn edit(&mut self, action: Action) -> Result<Effect, Error> {
        let view = self.view();
        if action.version != view.version {
            return Err(Error::Stale);
        }
        let request = match (view.state, action.action) {
            (State::Retry, Intent::Retry {}) => self.retry().ok_or(Error::Stale)?.clone(),
            (State::Ready | State::Conflict | State::Failed, Intent::Refresh {}) => self.list()?,
            (State::Ready, Intent::Save { name, template }) if view.can_save => {
                let scene = self.panel.scene()?;
                self.save(
                    None,
                    Workspace {
                        name,
                        template,
                        applications: scene.applications.clone(),
                    },
                    Some(scene.layout.clone()),
                )?
            }
            (State::Ready, Intent::Rename { key, name }) => {
                let id = self.key(&key)?;
                let mut workspace = self.find(id)?.workspace.clone();
                if workspace.name == name {
                    return Ok(Effect::Unchanged);
                }
                workspace.name = name;
                self.save(Some(id), workspace, None)?
            }
            (State::Ready, Intent::Update { key }) if view.can_update => {
                let id = self.key(&key)?;
                let Some(layout) = self.panel.scene()?.placements(self.find(id)?) else {
                    self.panel.failed();
                    return Err(Error::Invalid);
                };
                let Some(request) = self.autosave(id, layout)? else {
                    return Ok(Effect::Unchanged);
                };
                request
            }
            (State::Ready, Intent::Autosave { key, enabled }) => {
                self.select_autosave(self.key(&key)?, enabled)?;
                return Ok(Effect::Unchanged);
            }
            (State::Ready, Intent::Delete { key }) => self.delete(self.key(&key)?)?,
            (State::Ready, Intent::Restore { key }) if view.can_restore => {
                let id = self.key(&key)?;
                if !self.panel.scene()?.matches_documents(self.find(id)?) {
                    self.panel.failed();
                    return Err(Error::Invalid);
                }
                // Approval changes filter the list without necessarily
                // changing its revision. Check the exact selected entry too.
                let expected = (self.snapshot()?.revision, self.find(id)?.clone());
                let request = self.list()?;
                self.panel.autosave = None;
                self.panel.confirming = Some(expected);
                request
            }
            _ => return Err(Error::Unavailable),
        };
        Ok(self.panel.send(request))
    }
}

impl WorkSession {
    fn panel_catalog(&mut self) -> Result<&mut Catalog, Error> {
        self.validate_playback(self.presented.ok_or(Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?;
        self.workspaces()
    }

    /// Opening a panel never launches a Work session. List only after the
    /// host has supplied a capability and bound the current controller.
    pub fn open_workspace_panel(&mut self) -> Result<Effect, Error> {
        let catalog = self.panel_catalog()?;
        if catalog.retry().is_some() || catalog.panel.state != State::Loading {
            return Ok(Effect::Unchanged);
        }
        let request = catalog.list()?;
        Ok(catalog.panel.send(request))
    }

    pub fn workspace_view(&self) -> Option<View> {
        self.validate_playback(self.presented?).ok()?;
        self.catalog.as_ref().map(Catalog::view)
    }

    /// A newer invalid or missing scene retires earlier geometry. Scene
    /// changes invalidate open confirmations without cancelling an RPC.
    pub fn update_workspace_scene(
        &mut self,
        stamp: FrameStamp,
        revision: u64,
        scene: Option<Scene>,
    ) -> Result<(), Error> {
        if self.presented != Some(stamp) {
            return Err(Error::Stale);
        }
        let catalog = self.panel_catalog()?;
        let panel = &mut catalog.panel;
        if revision <= panel.scene_floor {
            return Err(Error::Stale);
        }
        panel.scene_floor = revision;
        panel.retire_scene();
        if let Some(scene) = scene {
            let workspace = Workspace {
                name: "_".into(),
                template: Template::General,
                applications: scene.applications,
            };
            scene
                .layout
                .validate(&workspace)
                .map_err(|_| Error::Invalid)?;
            panel.scene = Some(Scene {
                applications: workspace.applications,
                layout: scene.layout,
            });
            catalog.observe_autosave_baseline();
        }
        Ok(())
    }

    pub fn workspace_action(&mut self, action: Action) -> Result<Effect, Error> {
        self.panel_catalog()?.edit(action)
    }

    /// Consume at the point of use. The resulting plan is a proposal for
    /// the host to reauthorize, never authority to launch an application.
    pub fn take_workspace_restore(&mut self) -> Result<Option<Restore>, Error> {
        let catalog = self.panel_catalog()?;
        let Some(id) = catalog.panel.confirmed.take() else {
            return Ok(None);
        };
        catalog.panel.version = next_version();
        let scene = catalog.panel.scene()?;
        let running = scene.applications.iter().map(|a| a.id).collect::<Vec<_>>();
        catalog
            .restore(id, &scene.layout.displays, &running, RestoreMode::Explicit)
            .map(Some)
    }

    /// Call immediately before handing the request to the paired transport.
    pub fn workspace_request<'a>(&self, attempt: &'a Attempt) -> Result<&'a Request, Error> {
        self.validate_playback(self.presented.ok_or(Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?;
        self.check_attempt(attempt)?;
        if let Some(ticket) = attempt.automatic {
            self.catalog
                .as_ref()
                .ok_or(Error::Unavailable)?
                .check_autosave(ticket)?;
        }
        Ok(&attempt.request)
    }

    fn check_attempt(&self, attempt: &Attempt) -> Result<(), Error> {
        let catalog = self.catalog.as_ref().ok_or(Error::Unavailable)?;
        if catalog.panel.attempt != Some(attempt.sequence)
            || catalog.retry() != Some(&attempt.request)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn finish_workspace_request(
        &mut self,
        attempt: Attempt,
        result: Result<Response, http::Error>,
    ) -> Result<(), Error> {
        // Layout changes can temporarily leave no presented frame while a
        // reply is in flight. Consume the reply only for the same catalog.
        // Another presented frame is still required to show or edit it.
        self.check_attempt(&attempt)?;
        match result {
            Ok(reply) => {
                let catalog = self.workspaces()?;
                if reply.generation != attempt.request.generation
                    || reply.request_id != attempt.request.request_id
                {
                    self.workspace_refused(&attempt.request, ErrorCode::InvalidRequest)?;
                    return Err(Error::Stale);
                }
                let confirming = catalog.panel.confirming.take();
                catalog.receive(&attempt.request, reply)?;
                if let Some((revision, expected)) = confirming {
                    if catalog.snapshot()?.revision != revision
                        || catalog.find(expected.id) != Ok(&expected)
                    {
                        catalog.panel.set(State::Conflict);
                        return Err(Error::Stale);
                    }
                    catalog.panel.confirmed = Some(expected.id);
                }
                Ok(())
            }
            Err(http::Error::Io(_)) if attempt.automatic.is_some() => {
                // A background write may already have reached the host. Require
                // an explicit refresh, never replay a potentially stale layout.
                self.workspace_refused(&attempt.request, ErrorCode::InvalidRequest)
            }
            Err(http::Error::Io(_)) => {
                self.workspaces()?.panel.set(State::Retry);
                Ok(())
            }
            Err(error) => {
                let code = error
                    .api_error()
                    .map_or(ErrorCode::PermissionRequired, |body| body.code);
                self.workspace_refused(&attempt.request, code)
            }
        }
    }
}

/// Each platform reads the current projection on its UI thread and submits
/// actions to the connection. Implementations must do network work off-thread.
pub trait WorkspaceUi {
    fn view(&self) -> Option<View>;
    fn open(&self) -> Result<(), Error>;
    fn submit(&self, action: Action) -> Result<(), Error>;
}

/// Limited mutable access for the workspace transport. It cannot change
/// attachment ownership or bypass the window controller's input teardown.
pub struct Controls<'a>(pub(super) &'a mut WorkSession);
impl Controls<'_> {
    pub fn bind(
        &mut self,
        caps: &http::HostCapabilities,
        stamp: FrameStamp,
        token: &str,
    ) -> Result<BindingId, Error> {
        self.0.bind_workspaces(caps, stamp, token)?;
        let panel = &mut self.0.workspaces()?.panel;
        if panel.binding.is_some() {
            return Err(Error::Stale);
        }
        let id = BindingId(next_version());
        panel.binding = Some(id);
        Ok(id)
    }

    pub fn check_binding(&self, id: BindingId) -> Result<(), Error> {
        if self.0.catalog.as_ref().and_then(|c| c.panel.binding) != Some(id) {
            return Err(Error::Stale);
        }
        Ok(())
    }
    pub fn retire_binding(&mut self, id: BindingId) -> Result<(), Error> {
        self.check_binding(id)?;
        self.0.catalog = None;
        self.0.catalog_retired = true;
        Ok(())
    }
    pub fn update_scene(
        &mut self,
        stamp: FrameStamp,
        revision: u64,
        scene: Option<Scene>,
    ) -> Result<(), Error> {
        self.0.update_workspace_scene(stamp, revision, scene)
    }
    pub fn begin(&mut self, action: Option<Action>) -> Result<Effect, Error> {
        match action {
            Some(action) => self.0.workspace_action(action),
            None => self.0.open_workspace_panel(),
        }
    }
    pub fn finish(
        &mut self,
        attempt: Attempt,
        result: Result<Response, http::Error>,
    ) -> Result<(), Error> {
        self.0.finish_workspace_request(attempt, result)
    }
    pub fn take_restore(&mut self) -> Result<Option<Restore>, Error> {
        self.0.take_workspace_restore()
    }
}
