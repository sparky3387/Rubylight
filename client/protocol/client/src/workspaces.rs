//! Shared Nightjar workspace transport. Each connection is scoped to one
//! paired host and one controller attachment. Calls never hold the window
//! controller lock across capability discovery or network I/O.

use crate::http::{self, HostCapabilities, HostClient};
use nightjar_policy::workstation::{
    FrameStamp,
    catalog::{Error, Restore},
    panel::{Action, Attempt, BindingId, Effect, Intent, Scene, View, WorkspaceUi},
    windows::{SurfaceKind, WindowController},
};
use rubylight_native_api::workstation_workspaces::{Request, Response};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

mod autosave;

trait PairedHost: Send + Sync {
    fn offered(&self) -> Result<bool, http::Error>;
    fn sync(&self, request: &Request) -> Result<Response, http::Error>;
    fn cancel(&self);
}
impl PairedHost for HostClient {
    fn offered(&self) -> Result<bool, http::Error> {
        self.native_capabilities_with_files()
            .map(|caps| caps.offers_workstation_workspaces())
    }
    fn sync(&self, request: &Request) -> Result<Response, http::Error> {
        self.workstation_workspaces(request)
    }
    fn cancel(&self) {
        self.cancel_pending_requests()
    }
}

struct Binding {
    controller: Weak<Mutex<WindowController>>,
    id: BindingId,
    stamp: FrameStamp,
    host: Arc<dyn PairedHost>,
    wake: Box<dyn Fn() + Send + Sync>,
    timer: Mutex<autosave::Timer>,
    closed: AtomicBool,
}

impl Binding {
    fn access<T>(
        &self,
        apply: impl FnOnce(&mut WindowController) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let controller = self.controller.upgrade().ok_or(Error::Unavailable)?;
        let mut controller = controller.lock().map_err(|_| Error::Unavailable)?;
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        controller.workspace_controls().check_binding(self.id)?;
        controller
            .session()
            .validate_playback(self.stamp)
            .map_err(|_| Error::Stale)?;
        apply(&mut controller)
    }

    fn post(&self, attempt: &Attempt) -> Result<Response, http::Error> {
        let check = || {
            self.access(|w| w.session().workspace_request(attempt).map(|_| ()))
                .is_ok()
        };
        if !check() || !self.host.offered()? || !check() {
            return Err(http::Error::workspace_access_lost());
        }
        self.host.sync(attempt.request())
    }

    fn complete(self: &Arc<Self>, attempt: Attempt, reply: Result<Response, http::Error>) {
        let _ = self.access(|w| {
            w.workspace_controls().finish(attempt, reply)?;
            // A newer scene may have arrived while this write was in flight.
            self.schedule(w)
        });
        (self.wake)();
    }
}

/// Keep this with the live Work attachment, independently of whether its
/// workspace manager is visible. Dropping it cancels only its own client.
pub struct WorkspaceConnection {
    binding: Arc<Binding>,
}

impl WorkspaceConnection {
    /// Use a dedicated paired client for the authenticated attachment's PC.
    /// No client-provided view, action or host family can create an attachment.
    pub fn bind(
        controller: &Arc<Mutex<WindowController>>,
        stamp: FrameStamp,
        caps: &HostCapabilities,
        attachment: &str,
        client: HostClient,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let id = controller
            .lock()
            .map_err(|_| Error::Unavailable)?
            .workspace_controls()
            .bind(caps, stamp, attachment)?;
        Ok(Self {
            binding: Arc::new(Binding {
                controller: Arc::downgrade(controller),
                id,
                stamp,
                host: Arc::new(client),
                wake: Box::new(wake),
                timer: Mutex::default(),
                closed: AtomicBool::new(false),
            }),
        })
    }

    /// Capture placement from this connection's current rendered tracks.
    /// Use the child monitor arrangement bound to those same tracks.
    pub fn update_video_scene(&self, video: &crate::work_video::Video) -> Result<(), Error> {
        self.binding.access(|w| {
            let (revision, scene) = video.workspace_scene(w)?;
            w.workspace_controls()
                .update_scene(self.binding.stamp, revision, Some(scene))?;
            self.binding.schedule(w)
        })?;
        (self.binding.wake)();
        Ok(())
    }

    /// Monitor scenes come from the trusted desktop integration. Application
    /// tracks require their own immutable mapping in update_video_scene.
    pub fn update_scene(&self, revision: u64, scene: Option<Scene>) -> Result<(), Error> {
        let result = self.binding.access(|w| {
            let snapshot = w.snapshot().ok_or(Error::Stale)?;
            if snapshot.stamp != self.binding.stamp
                || snapshot.revision != revision
                || (scene.is_some()
                    && snapshot
                        .surfaces
                        .iter()
                        .any(|s| s.kind != SurfaceKind::Monitor))
            {
                return Err(Error::Stale);
            }
            w.workspace_controls()
                .update_scene(self.binding.stamp, revision, scene)?;
            self.binding.schedule(w)
        });
        (self.binding.wake)();
        result
    }

    /// Consumed by the active Work controller, only after confirmation and
    /// before applying any placement or requesting host-approved app opens.
    pub fn take_restore(&self) -> Result<Option<Restore>, Error> {
        self.binding
            .access(|w| w.workspace_controls().take_restore())
    }

    fn start(&self, action: Option<Action>) -> Result<(), Error> {
        let local_change = matches!(
            &action,
            Some(Action {
                action: Intent::Autosave { .. },
                ..
            })
        );
        let effect = self
            .binding
            .access(|w| w.workspace_controls().begin(action))?;
        match effect {
            Effect::Unchanged if !local_change => return Ok(()),
            Effect::Unchanged => {}
            Effect::Send(attempt) => {
                // Keep the original attempt available if the OS refuses to
                // start the worker. Never implicitly retry a write.
                let worker = attempt.clone();
                let binding = self.binding.clone();
                let spawned =
                    std::thread::Builder::new()
                        .name("workspaces".into())
                        .spawn(move || {
                            let reply = binding.post(&worker);
                            binding.complete(worker, reply);
                        });
                if let Err(error) = spawned {
                    self.binding.complete(attempt, Err(http::Error::Io(error)));
                    return Err(Error::Unavailable);
                }
            }
        }
        (self.binding.wake)();
        Ok(())
    }
}

impl WorkspaceUi for WorkspaceConnection {
    fn view(&self) -> Option<View> {
        self.binding
            .access(|w| w.session().workspace_view().ok_or(Error::Unavailable))
            .ok()
    }
    fn open(&self) -> Result<(), Error> {
        self.start(None)
    }
    fn submit(&self, action: Action) -> Result<(), Error> {
        self.start(Some(action))
    }
}
impl Drop for WorkspaceConnection {
    fn drop(&mut self) {
        self.binding.closed.store(true, Ordering::Release);
        self.binding.host.cancel();
        // Drop may occur inside a callback already holding the controller.
        // The atomic close above always fences pending I/O in that case.
        if let Some(controller) = self.binding.controller.upgrade()
            && let Ok(mut locked) = controller.try_lock()
        {
            let _ = locked.workspace_controls().retire_binding(self.binding.id);
        }
    }
}
