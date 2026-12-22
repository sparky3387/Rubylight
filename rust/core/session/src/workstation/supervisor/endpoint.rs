//! Limited helper side of the private control channel. The OS supplies
//! observations and the STA factory. The lifecycle runs identically in tests.

use super::{
    Application, ApprovalScope, Approvals, ChildDesktop, ChildSessions, Command, LaunchReply,
    LaunchRequest, ProviderError, Provision, Reply, Request, Responder, Result, Role, Selection,
    Status, require,
};
use crate::workstation::presentation::bridge::Binding;
use crate::workstation::retained::RetainedDesktop;

/// Only worker-local state may translate a catalog reference into a launch
/// or a window. Selecting and binding video can never start an app.
pub trait WorkerHandler<W> {
    fn provision(&mut self, _worker: &W, _approval: Provision) -> Result<()> {
        Err(ProviderError::Unavailable)
    }
    fn withdraw(&mut self, _worker: &W, _id: u64) -> Result<()> {
        Err(ProviderError::Unavailable)
    }
    fn launch(
        &mut self,
        worker: &W,
        generation: u64,
        request: LaunchRequest,
    ) -> Result<LaunchReply>;
    fn select(
        &mut self,
        worker: &W,
        generation: u64,
        scope: ApprovalScope,
        application: Application,
    ) -> Result<Selection>;
    fn bind(&mut self, worker: &W, binding: Binding) -> Result<()>;
}

pub trait HelperPlatform {
    type Worker;
    type Peer;

    /// Require the signed-in physical console before creating its controller.
    fn owner(&self, parent: u32, prompt: bool) -> Result<RetainedDesktop>;
    /// Observe the limited child from inside its active desktop.
    fn enter(&self, pair: ChildSessions) -> Result<Self::Worker>;
    /// Bind the independently launched process and return its verified logon.
    fn pin(&self, pair: ChildSessions, pid: u32, created: u64) -> Result<(Self::Peer, u64)>;
    fn check_peer(&self, peer: &Self::Peer) -> Result<()>;
    fn check_worker(&self, worker: &Self::Worker) -> Result<()>;
    /// The identity check bracketing a separate worker operation. A watched
    /// worker may check its live identity and uninterrupted route watches
    /// here. Startup, heartbeat and application commands use the full check.
    fn check_worker_identity(&self, worker: &Self::Worker) -> Result<()> {
        self.check_worker(worker)
    }
}

/// One instance per authenticated pipe. Only the owner holds a connection
/// and only the child can attest its own input desktop.
pub struct Endpoint<P: HelperPlatform> {
    responder: Responder,
    platform: P,
    desktop: Option<RetainedDesktop>,
    peer: Option<P::Peer>,
    worker: Option<P::Worker>,
    approvals: Approvals,
}

impl<P: HelperPlatform> Endpoint<P> {
    pub fn new(role: Role, platform: P) -> Self {
        Self {
            responder: Responder::new(role),
            platform,
            desktop: None,
            peer: None,
            worker: None,
            approvals: Approvals::default(),
        }
    }

    pub fn finished(&self) -> bool {
        self.responder.finished()
    }

    pub fn heartbeat(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| self.platform.check_worker(worker).is_err())
        {
            self.worker = None;
        }
    }

    pub fn answer(&mut self, request: Request) -> Result<Reply> {
        self.answer_with_worker(request, None)
    }

    /// The private service pipe may only dispatch against the current,
    /// authenticated child, never the console owner or a fenced worker.
    pub fn bound_worker(&self) -> Option<(&P::Worker, u64)> {
        if !self.worker_bound() {
            return None;
        }
        Some((self.worker.as_ref()?, self.responder.generation?))
    }

    pub fn worker_bound(&self) -> bool {
        self.worker.is_some() && matches!(self.responder.phase, super::Phase::Bound)
    }

    pub fn answer_with_worker(
        &mut self,
        request: Request,
        video: Option<&mut dyn WorkerHandler<P::Worker>>,
    ) -> Result<Reply> {
        self.responder
            .answer(request, |generation, command| match command {
                Command::Open { parent, prompt } => {
                    let owner = self.platform.owner(parent, prompt)?;
                    let pair = self.desktop.insert(owner).connect(generation)?;
                    require(pair.parent == parent)?;
                    Ok(Status::Connected { child: pair.child })
                }
                Command::Enter { parent, child } => {
                    self.worker = Some(self.platform.enter(ChildSessions { parent, child })?);
                    Ok(Status::Ready {})
                }
                Command::Pin { pid, created } => {
                    let owner = self.desktop.as_mut().ok_or(ProviderError::Unavailable)?;
                    let pair = owner.recheck(generation)?;
                    let (peer, logon) = self.platform.pin(pair, pid, created)?;
                    require(logon != 0 && owner.recheck(generation)? == pair)?;
                    self.peer = Some(peer);
                    Ok(Status::Pinned { logon })
                }
                Command::Check {} => {
                    if let Some(owner) = &mut self.desktop {
                        let pair = owner.recheck(generation)?;
                        self.platform
                            .check_peer(self.peer.as_ref().ok_or(ProviderError::Unavailable)?)?;
                        require(owner.recheck(generation)? == pair)?;
                    } else {
                        self.platform.check_worker_identity(
                            self.worker.as_ref().ok_or(ProviderError::Unavailable)?,
                        )?;
                    }
                    Ok(Status::Checked {})
                }
                Command::ProvisionApplication { approval } => {
                    let worker = self.worker.as_ref().ok_or(ProviderError::Unavailable)?;
                    self.platform.check_worker(worker)?;
                    self.approvals.insert(&approval)?;
                    let key = approval.key;
                    video
                        .ok_or(ProviderError::Unavailable)?
                        .provision(worker, *approval)?;
                    self.platform.check_worker(worker)?;
                    Ok(Status::Provisioned { key })
                }
                Command::WithdrawApplication { key } => {
                    let worker = self.worker.as_ref().ok_or(ProviderError::Unavailable)?;
                    self.platform.check_worker(worker)?;
                    self.approvals.withdraw(key)?;
                    video
                        .ok_or(ProviderError::Unavailable)?
                        .withdraw(worker, key.id())?;
                    self.platform.check_worker(worker)?;
                    Ok(Status::Withdrawn { key })
                }
                Command::ApplicationLaunch { request } => {
                    let worker = self.worker.as_ref().ok_or(ProviderError::Unavailable)?;
                    self.platform.check_worker(worker)?;
                    let reply = video
                        .filter(|_| self.approvals.current(request.application_id()).is_some())
                        .and_then(|handler| handler.launch(worker, generation, request).ok())
                        .unwrap_or(LaunchReply::Unavailable {});
                    self.platform.check_worker(worker)?;
                    Ok(Status::ApplicationLaunch { reply })
                }
                Command::SelectVideo { application, scope } => {
                    let worker = self.worker.as_ref().ok_or(ProviderError::Unavailable)?;
                    self.platform.check_worker(worker)?;
                    let selection = video.and_then(|handler| {
                        handler.select(worker, generation, scope, application).ok()
                    });
                    self.platform.check_worker(worker)?;
                    Ok(match selection {
                        Some(selection) => Status::VideoSelected {
                            application,
                            selection,
                        },
                        None => Status::VideoMissing {},
                    })
                }
                Command::BindVideo { pipe, selection } => {
                    let worker = self.worker.as_ref().ok_or(ProviderError::Unavailable)?;
                    self.platform.check_worker(worker)?;
                    let binding = Binding::new(generation, selection, pipe)?;
                    let bound = video.is_some_and(|handler| handler.bind(worker, binding).is_ok());
                    self.platform.check_worker(worker)?;
                    Ok(if bound {
                        Status::VideoBound {}
                    } else {
                        Status::VideoMissing {}
                    })
                }
                Command::Stop {} => {
                    self.worker = None;
                    Ok(Status::Stopped {})
                }
                Command::End {} => {
                    self.peer = None;
                    if let Some(owner) = &mut self.desktop {
                        owner.end(generation)?;
                    }
                    Ok(Status::Ended {})
                }
            })
    }
}
