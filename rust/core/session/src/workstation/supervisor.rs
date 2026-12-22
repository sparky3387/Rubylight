//! Private, same-machine lifecycle of a console owner and a child worker.
//!
//! The transport must authenticate both peers with OS handles before using
//! this protocol. A request cannot supply a command line or executable path.
//! Neither endpoint transports credentials, input, user content or permissions.

use super::{
    SessionEvidence, SessionIdentity,
    child::{ChildDesktop, ChildSessions},
    presentation::{
        Surface,
        bridge::{self, AccessUnit, ApprovalScope, Binding, Leases, Port, Selection},
        feed::{Feed, WindowSource},
    },
    provider::ProviderError,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsString;

pub mod confirmation;
mod endpoint;
pub mod handshake;
mod launch;
mod provision;
pub use endpoint::{Endpoint, HelperPlatform, WorkerHandler};
pub use launch::{LaunchBackend, LaunchQueue, LaunchReply, LaunchRequest, LaunchTicket};
use provision::Approvals;
pub use provision::{ApprovalKey, Provision};
pub use rubylight_native_api::workspace::{Application, MAX_APPLICATIONS};

type Result<T> = std::result::Result<T, ProviderError>;

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(ProviderError::Unavailable)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Worker,
}

pub struct HelperArgs {
    pub role: Role,
    pub host: u32,
    pub pipe: String,
}

pub fn valid_pipe_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, ch)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
        && id.bytes().any(|b| b != b'-' && b != b'0')
}

impl HelperArgs {
    /// Called before normal host dispatch. A malformed or combined helper
    /// invocation must never run the host, even if another option comes first.
    pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Option<Self>> {
        let args: Vec<_> = args.collect();
        if !args
            .iter()
            .any(|arg| arg.to_string_lossy().starts_with("--workstation-"))
        {
            return Ok(None);
        }
        let [flag, host, pipe] = args.as_slice() else {
            return Err(ProviderError::Unavailable);
        };
        let role = match flag.to_str() {
            Some("--workstation-owner") => Role::Owner,
            Some("--workstation-worker") => Role::Worker,
            _ => return Err(ProviderError::Unavailable),
        };
        let host = host.to_str().ok_or(ProviderError::Unavailable)?;
        require(host.bytes().all(|b| b.is_ascii_digit()))?;
        let host = host.parse().map_err(|_| ProviderError::Unavailable)?;
        let pipe = pipe.to_str().ok_or(ProviderError::Unavailable)?;
        require(!matches!(host, 0 | u32::MAX) && valid_pipe_id(pipe))?;
        Ok(Some(Self {
            role,
            host,
            pipe: pipe.to_owned(),
        }))
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
pub enum Command {
    Open {
        parent: u32,
        prompt: bool,
    },
    Enter {
        parent: u32,
        child: u32,
    },
    Pin {
        pid: u32,
        created: u64,
    },
    ProvisionApplication {
        approval: Box<Provision>,
    },
    WithdrawApplication {
        key: ApprovalKey,
    },
    ApplicationLaunch {
        request: LaunchRequest,
    },
    SelectVideo {
        application: Application,
        scope: ApprovalScope,
    },
    BindVideo {
        pipe: [u8; 16],
        selection: Selection,
    },
    Check {},
    Stop {},
    End {},
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    OwnerConsole,
    OwnerControl,
    OwnerSignIn,
    OwnerIdentity,
    OwnerRedirection,
    OwnerPlayback,
    OwnerMicrophone,
    OwnerSecurityKey,
    ChildDesktop,
    ClipboardHistory,
    ClipboardRoaming,
    ClipboardPrivacy,
    ChildAudio,
    ChildMicrophone,
    WorkerCheck,
}

impl std::fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl RefusalReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::OwnerConsole => "owner_console",
            Self::OwnerControl => "owner_control",
            Self::OwnerSignIn => "owner_sign_in",
            Self::OwnerIdentity => "owner_identity",
            Self::OwnerRedirection => "owner_redirection",
            Self::OwnerPlayback => "owner_playback",
            Self::OwnerMicrophone => "owner_microphone",
            Self::OwnerSecurityKey => "owner_security_key",
            Self::ChildDesktop => "child_desktop",
            Self::ClipboardHistory => "clipboard_history",
            Self::ClipboardRoaming => "clipboard_roaming",
            Self::ClipboardPrivacy => "clipboard_privacy",
            Self::ChildAudio => "child_audio",
            Self::ChildMicrophone => "child_microphone",
            Self::WorkerCheck => "worker_check",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "owner_console" => Some(Self::OwnerConsole),
            "owner_control" => Some(Self::OwnerControl),
            "owner_sign_in" => Some(Self::OwnerSignIn),
            "owner_identity" => Some(Self::OwnerIdentity),
            "owner_redirection" => Some(Self::OwnerRedirection),
            "owner_playback" => Some(Self::OwnerPlayback),
            "owner_microphone" => Some(Self::OwnerMicrophone),
            "owner_security_key" => Some(Self::OwnerSecurityKey),
            "child_desktop" => Some(Self::ChildDesktop),
            "clipboard_history" => Some(Self::ClipboardHistory),
            "clipboard_roaming" => Some(Self::ClipboardRoaming),
            "clipboard_privacy" => Some(Self::ClipboardPrivacy),
            "child_audio" => Some(Self::ChildAudio),
            "child_microphone" => Some(Self::ChildMicrophone),
            "worker_check" => Some(Self::WorkerCheck),
            _ => None,
        }
    }

    pub fn from_error(error: &ProviderError) -> Option<Self> {
        match error {
            ProviderError::Failed(code) => Self::from_code(code),
            ProviderError::Unavailable => None,
        }
    }

    pub fn into_error(self) -> ProviderError {
        ProviderError::failed(self.code())
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, tag = "status", rename_all = "snake_case")]
pub enum Status {
    Connected {
        child: u32,
    },
    Ready {},
    Pinned {
        logon: u64,
    },
    Provisioned {
        key: ApprovalKey,
    },
    Withdrawn {
        key: ApprovalKey,
    },
    ApplicationLaunch {
        reply: LaunchReply,
    },
    VideoSelected {
        application: Application,
        selection: Selection,
    },
    VideoBound {},
    VideoMissing {},
    Checked {},
    Stopped {},
    Ended {},
    Refused {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<RefusalReason>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    generation: u64,
    sequence: u64,
    command: Command,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    generation: u64,
    sequence: u64,
    status: Status,
}

impl Reply {
    pub fn is_refused(&self) -> bool {
        matches!(self.status, Status::Refused { .. })
    }

    pub fn refusal_reason(&self) -> Option<RefusalReason> {
        match self.status {
            Status::Refused { reason } => reason,
            _ => None,
        }
    }
}

impl Request {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn command(&self) -> Command {
        self.command.clone()
    }
}

#[derive(Clone, Copy)]
enum Phase {
    New,
    Connected,
    Bound,
    Fenced,
    Finished,
}

// Validate status on both sides. A reply for another operation must not
// complete the current one or leave the channel available for another End.
fn phase_after(generation: u64, command: Command, status: Status) -> Result<Phase> {
    use Command::*;
    Ok(match (command, status) {
        (Open { parent, .. }, Status::Connected { child }) => {
            ChildSessions { parent, child }.validate()?;
            Phase::Connected
        }
        (Enter { .. }, Status::Ready {}) | (Check {}, Status::Checked {}) => Phase::Bound,
        (Pin { .. }, Status::Pinned { logon }) if logon != 0 => Phase::Bound,
        (ProvisionApplication { approval }, Status::Provisioned { key }) if approval.key == key => {
            Phase::Bound
        }
        (WithdrawApplication { key }, Status::Withdrawn { key: echo }) if key == echo => {
            Phase::Bound
        }
        (ApplicationLaunch { request }, Status::ApplicationLaunch { reply })
            if request.accepts(generation, reply) =>
        {
            Phase::Bound
        }
        (
            SelectVideo { application, scope },
            Status::VideoSelected {
                application: echoed,
                selection,
            },
        ) if application == echoed
            && selection.application_id() == Some(application.id)
            && selection.matches(generation, scope) =>
        {
            Phase::Bound
        }
        (SelectVideo { .. }, Status::VideoMissing {})
        | (BindVideo { .. }, Status::VideoBound {} | Status::VideoMissing {}) => Phase::Bound,
        (Stop {}, Status::Stopped {}) | (End {}, Status::Ended {}) => Phase::Finished,
        (_, Status::Refused { .. }) => Phase::Fenced,
        _ => return Err(ProviderError::Unavailable),
    })
}

/// One lifetime per authenticated pipe. Only explicit cleanup remains
/// possible after a refusal. A framing error terminates the conversation.
struct Responder {
    role: Role,
    phase: Phase,
    generation: Option<u64>,
    sequence: u64,
}

impl Responder {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            phase: Phase::New,
            generation: None,
            sequence: 0,
        }
    }

    pub fn finished(&self) -> bool {
        matches!(self.phase, Phase::Finished)
    }

    pub fn answer(
        &mut self,
        request: Request,
        run: impl FnOnce(u64, Command) -> Result<Status>,
    ) -> Result<Reply> {
        use Command::*;
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        let Request {
            generation,
            sequence,
            command,
        } = request;
        require(
            generation != 0
                && self.generation.is_none_or(|g| g == generation)
                && self.sequence.checked_add(1) == Some(sequence),
        )?;
        match (self.role, phase, &command) {
            (Role::Owner, Phase::New, Open { parent, .. }) => {
                require(!matches!(*parent, 0 | u32::MAX))?
            }
            (Role::Worker, Phase::New, Enter { parent, child }) => ChildSessions {
                parent: *parent,
                child: *child,
            }
            .validate()?,
            (Role::Owner, Phase::Connected, Pin { pid, created }) => {
                require(!matches!(*pid, 0 | u32::MAX) && *created != 0)?
            }
            (_, Phase::Bound, Check {}) => (),
            (Role::Worker, Phase::Bound, ProvisionApplication { approval }) => {
                approval.validate()?
            }
            (Role::Worker, Phase::Bound, WithdrawApplication { key }) => key.validate()?,
            (Role::Worker, Phase::Bound, ApplicationLaunch { request }) => {
                request.validate(generation)?
            }
            (Role::Worker, Phase::Bound, SelectVideo { application, scope }) => {
                require(application.id != 0 && application.reopen != Some(0) && scope.valid())?;
            }
            (Role::Worker, Phase::Bound, BindVideo { pipe, selection }) => {
                Binding::new(generation, *selection, *pipe)?;
            }
            (Role::Owner, Phase::Connected | Phase::Bound | Phase::Fenced, End {})
            | (Role::Worker, Phase::Bound | Phase::Fenced, Stop {}) => (),
            _ => return Err(ProviderError::Unavailable),
        }
        self.generation = Some(generation);
        self.sequence = sequence;
        let status = match run(generation, command.clone()) {
            Ok(status) => status,
            Err(err) => Status::Refused {
                reason: RefusalReason::from_error(&err),
            },
        };
        self.phase = phase_after(generation, command, status)?;
        Ok(Reply {
            generation,
            sequence,
            status,
        })
    }
}

/// A separate data pipe for a pinned helper. Both ends authenticate before
/// exchanging media. The control pipe keeps its existing bounds and lifetime.
pub trait VideoLauncher: Launcher {
    type Media: Port + Send + 'static;
    fn prepare_media(&self, worker: &Self::Handle) -> Result<(Self::Media, String)>;
    fn verify_media(&self, worker: &Self::Handle, media: &Self::Media) -> Result<()>;
}

/// A job-pinned helper on a private OS-authenticated channel.
pub trait Channel {
    fn exchange(&mut self, request: Request) -> Result<Reply>;
    /// Wait for this exact helper. A stopped worker may be reaped by its
    /// owned job. An unacknowledged desktop sign-out is never inferred.
    fn reap(&mut self) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WorkerStamp {
    pub pid: u32,
    pub created: u64,
    pub logon: u64,
}

/// Local catalog scope only. The launcher derives it from the canonical
/// account identity it just verified at both OS sessions. Neither a SID nor
/// this key travels over either helper pipe. Every login must still establish
/// its own worker, generation, isolation, grants and attachment.
#[derive(PartialEq, Eq)]
pub struct AccountKey(String);

impl AccountKey {
    pub fn matches(&self, account: &str) -> bool {
        self.0 == account
    }
    pub fn from_verified_pair(console: &str, worker: &str) -> Result<Self> {
        require(!console.trim().is_empty() && console == worker)?;
        let mut digest = Sha256::new();
        digest.update(b"Rubylight.Workstation.WindowsAccount.v1\0");
        digest.update(console.as_bytes());
        Ok(Self(hex::encode(digest.finalize())))
    }
}

/// Implemented by the installed host. Launches are fixed-purpose. The
/// implementation must independently validate the OS session pair, worker
/// stamp and parent login, including before and after each live recheck.
pub trait Launcher {
    type Handle: Channel;
    fn owner(&mut self) -> Result<(Self::Handle, u32)>;
    fn worker(
        &mut self,
        owner: &Self::Handle,
        pair: ChildSessions,
    ) -> Result<(Self::Handle, WorkerStamp)>;
    fn verify(
        &self,
        owner: &Self::Handle,
        worker: &Self::Handle,
        pair: ChildSessions,
        stamp: WorkerStamp,
    ) -> Result<AccountKey>;
    fn verify_closed(&self, owner: &Self::Handle) -> Result<()>;

    /// Local pins only. An empty registry grants no launch authority.
    fn application_ids(&self) -> Vec<u64> {
        Vec::new()
    }
    fn provision(&self, _worker: &Self::Handle, _id: u64) -> Result<Provision> {
        Err(ProviderError::Unavailable)
    }
    fn forget_application(&mut self, _id: u64) {}
    /// Retire the worker's approvals. A launcher with separate persistent
    /// local policy can provision fresh pins at the next sign-in.
    fn finish_applications(&mut self) {
        for id in self.application_ids() {
            self.forget_application(id);
        }
    }
}

struct Link<H> {
    handle: H,
    generation: u64,
    sequence: u64,
    lost: bool,
    acknowledged: bool,
}

impl<H: Channel> Link<H> {
    fn new(handle: H, generation: u64) -> Self {
        Self {
            handle,
            generation,
            sequence: 0,
            lost: false,
            acknowledged: false,
        }
    }

    fn call(&mut self, command: Command) -> Result<Status> {
        require(!self.lost && !self.acknowledged)?;
        self.lost = true;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ProviderError::Unavailable)?;
        let reply = self.handle.exchange(Request {
            generation: self.generation,
            sequence: self.sequence,
            command: command.clone(),
        })?;
        require(reply.sequence == self.sequence && reply.generation == self.generation)?;
        phase_after(self.generation, command, reply.status)?;
        self.lost = false;
        if let Status::Refused { reason } = reply.status {
            return Err(reason.map_or(ProviderError::Unavailable, RefusalReason::into_error));
        }
        Ok(reply.status)
    }

    fn finish(&mut self, role: Role) -> Result<()> {
        if !self.acknowledged {
            match role {
                Role::Owner => require(self.call(Command::End {})? == Status::Ended {})?,
                Role::Worker => {
                    // A worker has no sign-out authority. Even a broken pipe
                    // must allow bounded teardown of this job before End.
                    // A failed owner pin leaves an inert, unentered worker.
                    // Reap only our own job without sending it any command.
                    if self.sequence != 0 {
                        let _ = self.call(Command::Stop {});
                    }
                }
            }
            self.acknowledged = true;
        }
        self.handle.reap()
    }
}

/// Retains both helpers across Nightjar detach. Dropping this value releases
/// the jobs but never sends End. Only explicit shutdown or startup rollback
/// requests sign-out. No session proof can grant a media or input capability.
pub struct SupervisedDesktop<L: Launcher> {
    launcher: L,
    prompt: bool,
    cleanup_uncertain: bool,
    generation: u64,
    owner: Option<Link<L::Handle>>,
    worker: Option<Link<L::Handle>>,
    evidence: Option<SessionEvidence>,
    pending_launch: Option<LaunchTicket>,
    approvals: Approvals,
}

impl<L: Launcher> SupervisedDesktop<L> {
    pub fn new(launcher: L, prompt: bool) -> Self {
        Self {
            launcher,
            prompt,
            cleanup_uncertain: false,
            generation: 0,
            owner: None,
            worker: None,
            evidence: None,
            pending_launch: None,
            approvals: Approvals::default(),
        }
    }

    /// Requires both the limited worker's local desktop observation and the
    /// console owner's independent process/token check on every use.
    pub fn session_evidence(&mut self, generation: u64) -> Result<SessionEvidence> {
        require(generation != 0 && generation == self.generation)?;
        let evidence = self.evidence.take().ok_or(ProviderError::Unavailable)?;
        let pair = ChildSessions {
            parent: evidence.console_session_id,
            child: evidence.target.session_id,
        };
        let stamp = Self::worker_stamp(&evidence);
        require(self.check_pair(pair, stamp)?.0 == evidence.target.account)?;
        self.evidence = Some(evidence.clone());
        Ok(evidence)
    }

    fn worker_stamp(evidence: &SessionEvidence) -> WorkerStamp {
        WorkerStamp {
            pid: evidence.target.worker_pid,
            created: evidence.target.worker_created,
            logon: evidence.target.logon_id,
        }
    }

    fn check_helpers(owner: &mut Link<L::Handle>, worker: &mut Link<L::Handle>) -> Result<()> {
        require(worker.call(Command::Check {})? == Status::Checked {})?;
        require(owner.call(Command::Check {})? == Status::Checked {})
    }

    fn check_pair(&mut self, pair: ChildSessions, stamp: WorkerStamp) -> Result<AccountKey> {
        let owner = self.owner.as_mut().ok_or(ProviderError::Unavailable)?;
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        let before = self
            .launcher
            .verify(&owner.handle, &worker.handle, pair, stamp)?;
        Self::check_helpers(owner, worker)?;
        let after = self
            .launcher
            .verify(&owner.handle, &worker.handle, pair, stamp)?;
        require(before == after)?;
        Ok(after)
    }
}

impl<L: VideoLauncher> SupervisedDesktop<L> {
    pub(super) fn application_launch(
        &mut self,
        surface: &Surface,
        request: LaunchRequest,
        still_allowed: impl FnOnce() -> bool,
    ) -> Result<LaunchReply> {
        let provider = &surface.provider;
        request.validate(provider.generation)?;
        require(request.scope() == ApprovalScope::for_surface(surface))?;
        require(self.session_evidence(provider.generation)?.target == provider.identity)?;
        if let LaunchRequest::Start { ticket } | LaunchRequest::Cancel { ticket } = request {
            require(self.pending_launch == Some(ticket))?;
        }
        if self.approvals.current(request.application_id()).is_none() {
            return Ok(LaunchReply::Unavailable {});
        }
        if !still_allowed() {
            if let LaunchRequest::Start { ticket } = request {
                self.cancel_application(provider.generation)?;
                return Ok(LaunchReply::Cancelled { ticket });
            }
            return Ok(LaunchReply::Unavailable {});
        }
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        let status = worker.call(Command::ApplicationLaunch { request })?;
        if let Status::ApplicationLaunch { reply } = status {
            match (request, reply) {
                (_, LaunchReply::Prepared { ticket }) => self.pending_launch = Some(ticket),
                (LaunchRequest::Start { ticket } | LaunchRequest::Cancel { ticket }, _)
                    if self.pending_launch == Some(ticket) =>
                {
                    self.pending_launch = None
                }
                _ => {}
            }
        }
        require(self.session_evidence(provider.generation)?.target == provider.identity)?;
        match status {
            Status::ApplicationLaunch { reply } => Ok(reply),
            _ => Err(ProviderError::Unavailable),
        }
    }

    /// Ask the pinned worker for an already-approved app instance. No
    /// process identity, title or handle crosses the helper boundary.
    pub(super) fn select_video(
        &mut self,
        surface: &Surface,
        application: Application,
    ) -> Result<Selection> {
        require(application.id != 0 && application.reopen != Some(0))?;
        let provider = &surface.provider;
        require(self.session_evidence(provider.generation)?.target == provider.identity)?;
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        let reply = worker.call(Command::SelectVideo {
            application,
            scope: ApprovalScope::for_surface(surface),
        })?;
        require(self.session_evidence(provider.generation)?.target == provider.identity)?;
        match reply {
            Status::VideoSelected { selection, .. } => Ok(selection),
            _ => Err(ProviderError::Unavailable),
        }
    }

    /// Mint a fresh pipe only for a surface authorized on this exact worker.
    /// Failure drops the pipe. A new selection cannot inherit its frame queue.
    pub(super) fn video(
        &mut self,
        leases: &mut Leases,
        selection: Selection,
        surface: Surface,
    ) -> Result<Feed<impl WindowSource<Encoded = AccessUnit> + use<L>>> {
        let provider = surface.provider.clone();
        let generation = provider.generation;
        require(selection.accepts(&surface))?;
        require(self.session_evidence(generation)?.target == provider.identity)?;
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        let (media, id) = self.launcher.prepare_media(&worker.handle)?;
        require(valid_pipe_id(&id))?;
        let pipe = uuid::Uuid::parse_str(&id)
            .map_err(|_| ProviderError::Unavailable)?
            .into_bytes();
        let binding = Binding::new(generation, selection, pipe)?;
        require(worker.call(Command::BindVideo { pipe, selection })? == Status::VideoBound {})?;
        self.launcher.verify_media(&worker.handle, &media)?;
        require(self.session_evidence(generation)?.target == provider.identity)?;
        bridge::connect(leases, media, binding, &provider, surface)
    }
}

impl<L: Launcher> ChildDesktop for SupervisedDesktop<L> {
    fn cancel_application(&mut self, generation: u64) -> Result<()> {
        let Some(ticket) = self.pending_launch else {
            return Ok(());
        };
        require(generation == self.generation)?;
        self.pending_launch = None;
        // The helper may already have expired this ticket. Neither response
        // can start an app. A lost pipe still has the independent deadline.
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        worker.call(Command::ApplicationLaunch {
            request: LaunchRequest::Cancel { ticket },
        })?;
        Ok(())
    }

    fn connect(&mut self, generation: u64) -> Result<ChildSessions> {
        require(
            !self.cleanup_uncertain
                && generation > self.generation
                && self.owner.is_none()
                && self.worker.is_none(),
        )?;
        self.generation = generation;
        let (handle, parent) = self.launcher.owner()?;
        require(!matches!(parent, 0 | u32::MAX))?;
        let owner = self.owner.insert(Link::new(handle, generation));
        let Status::Connected { child } = owner.call(Command::Open {
            parent,
            prompt: self.prompt,
        })?
        else {
            return Err(ProviderError::Unavailable);
        };
        let pair = ChildSessions { parent, child };
        pair.validate()?;
        let (handle, stamp) = self.launcher.worker(&owner.handle, pair)?;
        let worker = self.worker.insert(Link::new(handle, generation));
        let WorkerStamp {
            pid,
            created,
            logon,
        } = stamp;
        require(!matches!(pid, 0 | u32::MAX) && created != 0 && logon != 0)?;
        // Establish the independent desktop owner's pin before the worker
        // may initialize routes, including during delayed desktop startup.
        require(owner.call(Command::Pin { pid, created })? == Status::Pinned { logon })?;
        require(worker.call(Command::Enter { parent, child })? == Status::Ready {})?;
        let verified = self.check_pair(pair, stamp)?;
        self.provision_applications(pair, stamp, &verified)?;
        let account = verified.0;
        let evidence = SessionEvidence {
            target: SessionIdentity {
                provider: "native child session".into(),
                session_id: child,
                account: account.clone(),
                logon_id: logon,
                desktop: r"WinSta0\Default".into(),
                worker_pid: pid,
                worker_created: created,
            },
            console_session_id: parent,
            console_account: account,
            console_active: true,
            target_active: true,
        };
        evidence.verify().map_err(|_| ProviderError::Unavailable)?;
        self.evidence = Some(evidence);
        Ok(pair)
    }

    fn recheck(&mut self, generation: u64) -> Result<ChildSessions> {
        let evidence = self.session_evidence(generation)?;
        Ok(ChildSessions {
            parent: evidence.console_session_id,
            child: evidence.target.session_id,
        })
    }

    fn pinned_worker(&self, generation: u64) -> Result<Option<SessionEvidence>> {
        require(generation != 0 && generation == self.generation)?;
        self.evidence
            .clone()
            .map(Some)
            .ok_or(ProviderError::Unavailable)
    }

    fn with_checked_worker<T>(
        &mut self,
        generation: u64,
        pair: ChildSessions,
        run: impl FnOnce(Option<&SessionEvidence>) -> Result<T>,
    ) -> Result<T> {
        require(generation != 0 && generation == self.generation)?;
        // A single SYSTEM bracket covers both sets of helper checks and this
        // one operation. Keep the pin unavailable until every check succeeds.
        // Standalone session_evidence still has its own complete bracket.
        let evidence = self.evidence.take().ok_or(ProviderError::Unavailable)?;
        require(
            pair.parent == evidence.console_session_id && pair.child == evidence.target.session_id,
        )?;
        let stamp = Self::worker_stamp(&evidence);
        let owner = self.owner.as_mut().ok_or(ProviderError::Unavailable)?;
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        let before = self
            .launcher
            .verify(&owner.handle, &worker.handle, pair, stamp)?;
        require(before.0 == evidence.target.account)?;
        Self::check_helpers(owner, worker)?;
        let result = run(Some(&evidence));
        Self::check_helpers(owner, worker)?;
        require(
            self.launcher
                .verify(&owner.handle, &worker.handle, pair, stamp)?
                == before,
        )?;
        self.evidence = Some(evidence);
        result
    }

    fn end(&mut self, generation: u64) -> Result<()> {
        require(!self.cleanup_uncertain && generation != 0 && generation == self.generation)?;
        self.evidence = None;
        // The authority and encoder settings are for one worker lifetime.
        // Leave no pins for a later sign-in, even on failed initialization.
        self.launcher.finish_applications();
        self.approvals = Approvals::default();
        self.pending_launch = None;
        if let Some(worker) = &mut self.worker {
            worker.finish(Role::Worker)?;
            self.worker = None;
        }
        if let Some(owner) = &mut self.owner {
            if let Err(error) = owner.finish(Role::Owner) {
                if owner.lost {
                    // The trusted channel cannot be recovered. Release the
                    // helper job, never replay End, and surface uncertainty
                    // until local recovery rather than adopting a new child.
                    self.cleanup_uncertain = true;
                    self.owner = None;
                }
                return Err(error);
            }
            self.launcher.verify_closed(&owner.handle)?;
            self.owner = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
