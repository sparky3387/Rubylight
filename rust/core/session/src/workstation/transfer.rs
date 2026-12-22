//! Resumable Workstation Mode file transfer engine (`docs/designs/32-workstation-mode.md`).
//!
//! This module implements the portable authorization, continuity, bounded streaming, staging and
//! whole-content integrity rules for Workstation file transfers (`ActionKind::FilesRead` from the
//! workstation to the device, and `ActionKind::FilesWrite` from the device to the workstation).
//!
//! Security boundaries enforced here:
//!
//! * Every transfer is bound to one authenticated controller device, the original worker
//!   [`SessionIdentity`] (provider, session, account, logon, desktop, worker PID and creation
//!   stamp), an uninterrupted [`ActionContinuity`] token for the transfer direction, and explicit
//!   opaque [`ShareId`], [`SourceId`], [`DestinationId`], [`FileVersion`], exact byte length and
//!   whole-content SHA-256 digest. No raw filesystem paths or OS mounts exist in this layer.
//! * Every `begin`, chunk, `resume` and final publication reauthorizes live through
//!   [`Coordinator`] (`action_continuity`, `queue`, and `dispatch` with fresh provider isolation
//!   evidence) and rechecks the backing source/destination identity.
//! * Clean same-device disconnect leaves staging paused at the exact completed offset and allows
//!   explicit resume only with a fresh [`Attachment`], matching [`ActionContinuity`], unchanged
//!   [`SessionIdentity`], matching opaque target/version, exact offset and valid rotating token.
//!   Handoff, intervening owner, revocation, respective file grant loss, isolation loss or
//!   workstation restart rotates continuity and permanently aborts staging.
//! * Every step rotates a constant-time-verified random [`TransferToken`], blocking forged or
//!   delayed tokens. Interrupted reads or sink writes never publish partial final destinations.
//! * Final publication occurs only after all bytes are staged, whole-content SHA-256 matches in
//!   constant time, backing versions still match and final reauthorization succeeds.
//!
//! Private file records and pre-opened handles are supported. Selecting approved
//! Windows worker storage and publishing to a user-visible location remain the
//! responsibility of the owning application.

pub mod service;
pub mod storage;

use super::{
    ActionContinuity, ActionKind, Attachment, Phase, Refusal, Role, SessionIdentity, Workstation,
    provider::{Coordinator, CoordinatorError, CoordinatorPhase, WorkstationProvider},
};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    io::{self, Read, Write},
    num::NonZeroU64,
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// Default maximum bytes transferred per chunk request (64 KiB).
pub const DEFAULT_MAX_CHUNK_BYTES: usize = 64 * 1024;

/// Hard upper bound for a single chunk request (1 MiB).
pub const MAX_CHUNK_BYTES_CAP: usize = 1024 * 1024;

/// Default maximum bytes allowed for a single transfer (16 GiB).
pub const DEFAULT_MAX_TRANSFER_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Default maximum concurrent active transfers tracked by one engine.
pub const DEFAULT_MAX_ACTIVE_TRANSFERS: usize = 32;

/// Hard upper bound for concurrent active transfers tracked by one engine.
pub const MAX_ACTIVE_TRANSFERS_CAP: usize = 256;

const RETIRED_TOKEN_WINDOW: usize = 8;

/// Explicit opaque identity of a workstation/device share boundary. Never a raw OS path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShareId(NonZeroU64);

impl ShareId {
    pub fn new(raw: u64) -> Result<Self, TransferError> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or(TransferError::InvalidIdentity)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Explicit opaque identity of a transfer source object. Never a raw OS path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(NonZeroU64);

impl SourceId {
    pub fn new(raw: u64) -> Result<Self, TransferError> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or(TransferError::InvalidIdentity)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Explicit opaque identity of a transfer destination target. Never a raw OS path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DestinationId(NonZeroU64);

impl DestinationId {
    pub fn new(raw: u64) -> Result<Self, TransferError> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or(TransferError::InvalidIdentity)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Explicit opaque version/revision of a file bound to a transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileVersion(NonZeroU64);

impl FileVersion {
    pub fn new(raw: u64) -> Result<Self, TransferError> {
        NonZeroU64::new(raw)
            .map(Self)
            .ok_or(TransferError::InvalidIdentity)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Opaque engine-generated identifier for one transfer instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransferId(Uuid);

/// Opaque rotating step token bound to one transfer and active attachment.
///
/// Compared in constant time and redacted from debug output.
#[derive(Clone, Copy)]
pub struct TransferToken([u8; 32]);

impl TransferToken {
    /// Construct a token from raw bytes (for example when decoding a caller request).
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn fresh() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }
}

impl PartialEq for TransferToken {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for TransferToken {}

impl fmt::Debug for TransferToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TransferToken([REDACTED])")
    }
}

/// Whole-content SHA-256 digest verified in constant time before final commit.
#[derive(Clone, Copy)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn of_slice(bytes: &[u8]) -> Self {
        let digest = Sha256::digest(bytes);
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        Self(out)
    }
}

impl PartialEq for Sha256Digest {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for Sha256Digest {}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256Digest({})", hex::encode(self.0))
    }
}

/// Transfer direction mapped strictly to `ActionKind::FilesRead` or `ActionKind::FilesWrite`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection {
    /// Read from the workstation workspace to the authenticated device (`ActionKind::FilesRead`).
    ReadFromWorkspace,
    /// Write from the authenticated device to the workstation workspace (`ActionKind::FilesWrite`).
    WriteToWorkspace,
}

impl TransferDirection {
    pub const fn action_kind(self) -> ActionKind {
        match self {
            Self::ReadFromWorkspace => ActionKind::FilesRead,
            Self::WriteToWorkspace => ActionKind::FilesWrite,
        }
    }
}

/// Explicit immutable identity and integrity specification bound to a transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferSpec {
    pub direction: TransferDirection,
    pub share: ShareId,
    pub source: SourceId,
    pub destination: DestinationId,
    pub file_version: FileVersion,
    pub total_size: u64,
    pub expected_sha256: Sha256Digest,
}

/// Bounded resource limits for [`TransferEngine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferLimits {
    pub max_chunk_bytes: usize,
    pub max_transfer_bytes: u64,
    pub max_active_transfers: usize,
}

impl Default for TransferLimits {
    fn default() -> Self {
        Self {
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
            max_transfer_bytes: DEFAULT_MAX_TRANSFER_BYTES,
            max_active_transfers: DEFAULT_MAX_ACTIVE_TRANSFERS,
        }
    }
}

impl TransferLimits {
    pub fn validate(self) -> Result<(), TransferError> {
        if self.max_chunk_bytes == 0
            || self.max_chunk_bytes > MAX_CHUNK_BYTES_CAP
            || self.max_active_transfers == 0
            || self.max_active_transfers > MAX_ACTIVE_TRANSFERS_CAP
        {
            return Err(TransferError::InvalidLimits);
        }
        Ok(())
    }
}

/// Handle returned when a transfer begins or resumes on a fresh attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferHandle {
    pub id: TransferId,
    pub token: TransferToken,
    pub offset: u64,
    pub total_size: u64,
}

/// Request to stream one bounded chunk at an exact offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkRequest {
    pub id: TransferId,
    pub token: TransferToken,
    pub offset: u64,
    pub size: usize,
}

/// Receipt returned after one chunk is authorized, read, hashed and staged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkReceipt {
    pub id: TransferId,
    pub next_token: TransferToken,
    pub offset: u64,
    pub remaining: u64,
}

/// Request to resume an interrupted same-device transfer on a fresh attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumeRequest {
    pub id: TransferId,
    pub token: TransferToken,
    pub spec: TransferSpec,
    pub expected_offset: u64,
}

/// Request to verify whole-content integrity, reauthorize publication and commit staging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitRequest {
    pub id: TransferId,
    pub token: TransferToken,
    pub spec: TransferSpec,
}

/// Result of a verified and committed transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletedTransfer {
    pub id: TransferId,
    pub spec: TransferSpec,
    pub committed_version: FileVersion,
    pub bytes_transferred: u64,
    pub sha256: Sha256Digest,
}

/// Read-only inspection view of an active transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferSnapshot {
    pub id: TransferId,
    pub direction: TransferDirection,
    pub share: ShareId,
    pub source: SourceId,
    pub destination: DestinationId,
    pub file_version: FileVersion,
    pub offset: u64,
    pub total_size: u64,
}

/// Current backing metadata observed for an explicit opaque source object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectState {
    pub share: ShareId,
    pub file_version: FileVersion,
    pub size: u64,
}

/// Failure reported by a [`TransferSource`] or [`StagingSink`] boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageError {
    NotFound,
    ShareMismatch,
    VersionMismatch,
    SizeMismatch,
    OffsetMismatch,
    Interrupted,
    Io(io::ErrorKind),
    Failed(String),
}

impl StorageError {
    pub fn failed(reason: impl Into<String>) -> Self {
        Self::Failed(reason.into())
    }
}

/// Narrow read boundary for an explicit opaque workspace source (no raw OS paths).
pub trait TransferSource {
    type Reader<'a>: Read + 'a
    where
        Self: 'a;

    /// Inspect current share, version and size of `(share, source)`.
    fn stat(&self, share: ShareId, source: SourceId) -> Result<ObjectState, StorageError>;

    /// Open a reader positioned at exact `offset` after rechecking `(share, source, expected_version)`.
    fn open_at(
        &mut self,
        share: ShareId,
        source: SourceId,
        expected_version: FileVersion,
        offset: u64,
    ) -> Result<Self::Reader<'_>, StorageError>;
}

/// Narrow staging and atomic publication boundary for an explicit opaque destination.
///
/// Implementations must isolate staged bytes from the final destination until `commit_staging`
/// succeeds, and `abort_staging` must leave the final destination completely untouched.
pub trait StagingSink {
    type Writer<'a>: Write + 'a
    where
        Self: 'a;

    /// Verify destination share, target identity and expected file version before starting,
    /// streaming, resuming or committing.
    fn verify_destination(
        &self,
        share: ShareId,
        destination: DestinationId,
        expected_version: FileVersion,
    ) -> Result<(), StorageError>;

    /// Create an isolated staging slot for `transfer_id`. Must not mutate the final destination.
    fn open_staging(
        &mut self,
        transfer_id: TransferId,
        spec: &TransferSpec,
    ) -> Result<(), StorageError>;

    /// Return the exact staged byte length currently held for `transfer_id`.
    fn staged_len(&self, transfer_id: TransferId) -> Result<u64, StorageError>;

    /// Re-read the isolated staged object and hash its actual bytes. Keep
    /// that object sealed against replacement or modification until commit
    /// or abort. An in-flight digest alone cannot detect storage corruption.
    fn seal_and_hash(&mut self, transfer_id: TransferId) -> Result<Sha256Digest, StorageError>;

    /// Open a writer positioned at `expected_offset` for the isolated staging slot.
    fn open_staging_writer(
        &mut self,
        transfer_id: TransferId,
        expected_offset: u64,
    ) -> Result<Self::Writer<'_>, StorageError>;

    /// Atomically publish the verified staged bytes to `(spec.share, spec.destination)` after
    /// rechecking version, size and `verified_sha256`.
    fn commit_staging(
        &mut self,
        transfer_id: TransferId,
        spec: &TransferSpec,
        verified_sha256: Sha256Digest,
    ) -> Result<FileVersion, StorageError>;

    /// Discard any staged data for `transfer_id`. Idempotent; final destination remains untouched.
    fn abort_staging(&mut self, transfer_id: TransferId);
}

/// Structured refusal or failure returned by [`TransferEngine`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferError {
    InvalidIdentity,
    InvalidLimits,
    DirectionMismatch,
    TooManyTransfers,
    DestinationBusy,
    UnknownTransfer,
    InvalidToken,
    StaleToken,
    DeviceMismatch,
    ResumeRequired,
    FreshAttachmentRequired,
    ContinuityLost,
    SessionIdentityChanged,
    SpecMismatch,
    ShareMismatch,
    VersionMismatch,
    SizeMismatch,
    OffsetMismatch,
    InvalidChunkSize,
    SizeExceeded,
    IncompleteTransfer,
    IntegrityMismatch,
    InterruptedRead,
    InterruptedWrite,
    Coordinator(CoordinatorError),
    Storage(StorageError),
}

struct ActiveTransfer {
    id: TransferId,
    spec: TransferSpec,
    device: String,
    session_identity: SessionIdentity,
    continuity: ActionContinuity,
    attachment: Attachment,
    current_token: TransferToken,
    retired_tokens: VecDeque<TransferToken>,
    offset: u64,
    hasher: Sha256,
}

impl ActiveTransfer {
    fn verify_token(&self, token: TransferToken) -> Result<(), TransferError> {
        if token == self.current_token {
            return Ok(());
        }
        if self.retired_tokens.iter().any(|old| *old == token) {
            return Err(TransferError::StaleToken);
        }
        Err(TransferError::InvalidToken)
    }

    fn rotate_token(&mut self) -> TransferToken {
        let old = self.current_token;
        if self.retired_tokens.len() >= RETIRED_TOKEN_WINDOW {
            self.retired_tokens.pop_front();
        }
        self.retired_tokens.push_back(old);
        let next = TransferToken::fresh();
        self.current_token = next;
        next
    }

    fn snapshot(&self) -> TransferSnapshot {
        TransferSnapshot {
            id: self.id,
            direction: self.spec.direction,
            share: self.spec.share,
            source: self.spec.source,
            destination: self.spec.destination,
            file_version: self.spec.file_version,
            offset: self.offset,
            total_size: self.spec.total_size,
        }
    }
}

struct AuthorizedStep {
    continuity: ActionContinuity,
    session_identity: SessionIdentity,
}

/// Resumable, continuity-checked file transfer engine over one [`Coordinator`].
pub struct TransferEngine {
    limits: TransferLimits,
    transfers: BTreeMap<TransferId, ActiveTransfer>,
}

impl Default for TransferEngine {
    fn default() -> Self {
        Self::with_default_limits()
    }
}

impl TransferEngine {
    pub fn new(limits: TransferLimits) -> Result<Self, TransferError> {
        limits.validate()?;
        Ok(Self {
            limits,
            transfers: BTreeMap::new(),
        })
    }

    pub fn with_default_limits() -> Self {
        Self {
            limits: TransferLimits::default(),
            transfers: BTreeMap::new(),
        }
    }

    pub fn limits(&self) -> TransferLimits {
        self.limits
    }

    pub fn active_count(&self) -> usize {
        self.transfers.len()
    }

    pub fn snapshot(&self, id: TransferId) -> Option<TransferSnapshot> {
        self.transfers.get(&id).map(ActiveTransfer::snapshot)
    }

    /// Begin a `FilesRead` transfer from the workstation workspace to an isolated device staging sink.
    pub fn begin_read<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        spec: TransferSpec,
        source: &impl TransferSource,
        sink: &mut impl StagingSink,
    ) -> Result<TransferHandle, TransferError> {
        if spec.direction != TransferDirection::ReadFromWorkspace {
            return Err(TransferError::DirectionMismatch);
        }
        self.check_begin_capacity(&spec)?;
        let auth = authorize_fresh(coordinator, attachment, ActionKind::FilesRead)?;
        verify_source_state(source, &spec)?;
        sink.verify_destination(spec.share, spec.destination, spec.file_version)
            .map_err(map_storage_error)?;
        self.insert_new_transfer(attachment, spec, auth, sink)
    }

    /// Begin a `FilesWrite` transfer from an authenticated device to an isolated workspace staging sink.
    pub fn begin_write<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        spec: TransferSpec,
        sink: &mut impl StagingSink,
    ) -> Result<TransferHandle, TransferError> {
        if spec.direction != TransferDirection::WriteToWorkspace {
            return Err(TransferError::DirectionMismatch);
        }
        self.check_begin_capacity(&spec)?;
        let auth = authorize_fresh(coordinator, attachment, ActionKind::FilesWrite)?;
        sink.verify_destination(spec.share, spec.destination, spec.file_version)
            .map_err(map_storage_error)?;
        self.insert_new_transfer(attachment, spec, auth, sink)
    }

    /// Stream one bounded chunk for a `FilesRead` transfer after live reauthorization.
    pub fn read_chunk<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: ChunkRequest,
        source: &mut impl TransferSource,
        sink: &mut impl StagingSink,
    ) -> Result<ChunkReceipt, TransferError> {
        let (spec, expected_offset) = self.validate_chunk_entry(
            coordinator,
            attachment,
            request,
            TransferDirection::ReadFromWorkspace,
            sink,
        )?;
        if let Err(err) = verify_source_state(source, &spec) {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = sink
            .verify_destination(spec.share, spec.destination, spec.file_version)
            .map_err(map_storage_error)
        {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = verify_staged_offset(sink, request.id, expected_offset) {
            self.abort_internal(request.id, sink);
            return Err(err);
        }

        let mut buf = zeroize::Zeroizing::new(vec![0u8; request.size]);
        let read_result = source
            .open_at(spec.share, spec.source, spec.file_version, expected_offset)
            .map_err(map_storage_error)
            .and_then(|mut reader| {
                read_exact_bounded(&mut reader, &mut buf)
                    .map_err(|_| TransferError::InterruptedRead)
            });
        if let Err(err) = read_result {
            if matches!(
                err,
                TransferError::ShareMismatch
                    | TransferError::VersionMismatch
                    | TransferError::SizeMismatch
                    | TransferError::OffsetMismatch
            ) {
                self.abort_internal(request.id, sink);
            }
            return Err(err);
        }

        // Reading a stream can block across a provider or routing change.
        // Recheck before any bytes enter the destination.
        if let Err(error) = coordinator.recheck_isolation() {
            self.abort_internal(request.id, sink);
            return Err(TransferError::Coordinator(error));
        }
        self.stage_and_advance(request.id, expected_offset, &buf, sink)
    }

    /// Stream one bounded chunk from a caller [`Read`] stream for a `FilesWrite` transfer after
    /// live reauthorization.
    pub fn write_chunk<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: ChunkRequest,
        reader: &mut impl Read,
        sink: &mut impl StagingSink,
    ) -> Result<ChunkReceipt, TransferError> {
        let (spec, expected_offset) = self.validate_chunk_entry(
            coordinator,
            attachment,
            request,
            TransferDirection::WriteToWorkspace,
            sink,
        )?;
        if let Err(err) = sink
            .verify_destination(spec.share, spec.destination, spec.file_version)
            .map_err(map_storage_error)
        {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = verify_staged_offset(sink, request.id, expected_offset) {
            self.abort_internal(request.id, sink);
            return Err(err);
        }

        let mut buf = zeroize::Zeroizing::new(vec![0u8; request.size]);
        if read_exact_bounded(reader, &mut buf).is_err() {
            return Err(TransferError::InterruptedWrite);
        }

        // Reading a stream can block across a provider or routing change.
        // Recheck before any bytes enter the destination.
        if let Err(error) = coordinator.recheck_isolation() {
            self.abort_internal(request.id, sink);
            return Err(TransferError::Coordinator(error));
        }
        self.stage_and_advance(request.id, expected_offset, &buf, sink)
    }

    /// Resume a paused `FilesRead` transfer on a fresh same-device attachment after verifying
    /// continuity, original worker identity, backing source/destination identity and exact offset.
    pub fn resume_read<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: ResumeRequest,
        source: &impl TransferSource,
        sink: &mut impl StagingSink,
    ) -> Result<TransferHandle, TransferError> {
        if request.spec.direction != TransferDirection::ReadFromWorkspace {
            return Err(TransferError::DirectionMismatch);
        }
        self.resume_internal(coordinator, attachment, request, Some(source), sink)
    }

    /// Resume a paused `FilesWrite` transfer on a fresh same-device attachment after verifying
    /// continuity, original worker identity, destination identity and exact offset.
    pub fn resume_write<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: ResumeRequest,
        sink: &mut impl StagingSink,
    ) -> Result<TransferHandle, TransferError> {
        if request.spec.direction != TransferDirection::WriteToWorkspace {
            return Err(TransferError::DirectionMismatch);
        }
        self.resume_internal::<P, NoSource>(coordinator, attachment, request, None, sink)
    }

    /// Reauthorize publication, recheck source/destination identity and whole-content SHA-256,
    /// and atomically publish a completed `FilesRead` transfer.
    pub fn commit_read<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: CommitRequest,
        source: &impl TransferSource,
        sink: &mut impl StagingSink,
    ) -> Result<CompletedTransfer, TransferError> {
        if request.spec.direction != TransferDirection::ReadFromWorkspace {
            return Err(TransferError::DirectionMismatch);
        }
        self.commit_internal(coordinator, attachment, request, Some(source), sink)
    }

    /// Reauthorize publication, recheck destination identity and whole-content SHA-256,
    /// and atomically publish a completed `FilesWrite` transfer.
    pub fn commit_write<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: CommitRequest,
        sink: &mut impl StagingSink,
    ) -> Result<CompletedTransfer, TransferError> {
        if request.spec.direction != TransferDirection::WriteToWorkspace {
            return Err(TransferError::DirectionMismatch);
        }
        self.commit_internal::<P, NoSource>(coordinator, attachment, request, None, sink)
    }

    /// Explicitly abort a transfer and discard its staging without touching any final destination.
    pub fn abort(&mut self, id: TransferId, sink: &mut impl StagingSink) -> bool {
        if self.transfers.remove(&id).is_none() {
            return false;
        }
        sink.abort_staging(id);
        true
    }

    fn check_begin_capacity(&self, spec: &TransferSpec) -> Result<(), TransferError> {
        if spec.total_size > self.limits.max_transfer_bytes {
            return Err(TransferError::SizeExceeded);
        }
        if self.transfers.len() >= self.limits.max_active_transfers {
            return Err(TransferError::TooManyTransfers);
        }
        if self
            .transfers
            .values()
            .any(|t| t.spec.share == spec.share && t.spec.destination == spec.destination)
        {
            return Err(TransferError::DestinationBusy);
        }
        Ok(())
    }

    fn insert_new_transfer(
        &mut self,
        attachment: &Attachment,
        spec: TransferSpec,
        auth: AuthorizedStep,
        sink: &mut impl StagingSink,
    ) -> Result<TransferHandle, TransferError> {
        let id = TransferId(Uuid::new_v4());
        sink.open_staging(id, &spec).map_err(map_storage_error)?;
        if let Err(err) = verify_staged_offset(sink, id, 0) {
            sink.abort_staging(id);
            return Err(err);
        }
        let token = TransferToken::fresh();
        let record = ActiveTransfer {
            id,
            spec,
            device: attachment.device.clone(),
            session_identity: auth.session_identity,
            continuity: auth.continuity,
            attachment: attachment.clone(),
            current_token: token,
            retired_tokens: VecDeque::new(),
            offset: 0,
            hasher: Sha256::new(),
        };
        self.transfers.insert(id, record);
        Ok(TransferHandle {
            id,
            token,
            offset: 0,
            total_size: spec.total_size,
        })
    }

    fn validate_chunk_entry<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: ChunkRequest,
        expected_direction: TransferDirection,
        sink: &mut impl StagingSink,
    ) -> Result<(TransferSpec, u64), TransferError> {
        let (
            spec,
            expected_offset,
            bound_device,
            bound_attachment,
            bound_continuity,
            bound_identity,
        ) = {
            let record = self
                .transfers
                .get(&request.id)
                .ok_or(TransferError::UnknownTransfer)?;
            if record.spec.direction != expected_direction {
                return Err(TransferError::DirectionMismatch);
            }
            record.verify_token(request.token)?;
            (
                record.spec,
                record.offset,
                record.device.clone(),
                record.attachment.clone(),
                record.continuity,
                record.session_identity.clone(),
            )
        };

        if request.size == 0 || request.size > self.limits.max_chunk_bytes {
            return Err(TransferError::InvalidChunkSize);
        }
        if request.offset != expected_offset {
            return Err(TransferError::OffsetMismatch);
        }
        let end_offset = request
            .offset
            .checked_add(request.size as u64)
            .ok_or(TransferError::SizeExceeded)?;
        if end_offset > spec.total_size {
            return Err(TransferError::SizeExceeded);
        }

        self.authorize_existing(
            coordinator,
            attachment,
            request.id,
            spec.direction,
            &bound_device,
            &bound_attachment,
            bound_continuity,
            &bound_identity,
            false,
            sink,
        )?;
        Ok((spec, expected_offset))
    }

    fn stage_and_advance(
        &mut self,
        id: TransferId,
        expected_offset: u64,
        data: &[u8],
        sink: &mut impl StagingSink,
    ) -> Result<ChunkReceipt, TransferError> {
        let write_res = sink
            .open_staging_writer(id, expected_offset)
            .map_err(|_| TransferError::InterruptedWrite)
            .and_then(|mut writer| {
                write_all_bounded(&mut writer, data)
                    .map_err(|_| TransferError::InterruptedWrite)?;
                writer.flush().map_err(|_| TransferError::InterruptedWrite)
            });
        if write_res.is_err() {
            self.abort_internal(id, sink);
            return Err(TransferError::InterruptedWrite);
        }
        let new_offset = expected_offset
            .checked_add(data.len() as u64)
            .ok_or(TransferError::SizeExceeded)?;
        if verify_staged_offset(sink, id, new_offset).is_err() {
            self.abort_internal(id, sink);
            return Err(TransferError::InterruptedWrite);
        }

        let record = self
            .transfers
            .get_mut(&id)
            .ok_or(TransferError::UnknownTransfer)?;
        record.hasher.update(data);
        record.offset = new_offset;
        let next_token = record.rotate_token();
        let remaining = record.spec.total_size.saturating_sub(new_offset);
        Ok(ChunkReceipt {
            id,
            next_token,
            offset: new_offset,
            remaining,
        })
    }

    fn resume_internal<P: WorkstationProvider, S: TransferSource>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: ResumeRequest,
        source: Option<&S>,
        sink: &mut impl StagingSink,
    ) -> Result<TransferHandle, TransferError> {
        let (
            spec,
            current_offset,
            bound_device,
            bound_attachment,
            bound_continuity,
            bound_identity,
        ) = {
            let record = self
                .transfers
                .get(&request.id)
                .ok_or(TransferError::UnknownTransfer)?;
            if record.spec.direction != request.spec.direction {
                return Err(TransferError::DirectionMismatch);
            }
            record.verify_token(request.token)?;
            (
                record.spec,
                record.offset,
                record.device.clone(),
                record.attachment.clone(),
                record.continuity,
                record.session_identity.clone(),
            )
        };

        // Check authorization and continuity before revealing target/offset mismatches.
        self.authorize_existing(
            coordinator,
            attachment,
            request.id,
            spec.direction,
            &bound_device,
            &bound_attachment,
            bound_continuity,
            &bound_identity,
            true,
            sink,
        )?;

        if request.spec != spec {
            return Err(classify_spec_mismatch(&spec, &request.spec));
        }
        if request.expected_offset != current_offset {
            return Err(TransferError::OffsetMismatch);
        }
        if let Some(source) = source
            && let Err(err) = verify_source_state(source, &spec)
        {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = sink
            .verify_destination(spec.share, spec.destination, spec.file_version)
            .map_err(map_storage_error)
        {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = verify_staged_offset(sink, request.id, current_offset) {
            self.abort_internal(request.id, sink);
            return Err(err);
        }

        let record = self
            .transfers
            .get_mut(&request.id)
            .ok_or(TransferError::UnknownTransfer)?;
        record.attachment = attachment.clone();
        let next_token = record.rotate_token();
        Ok(TransferHandle {
            id: request.id,
            token: next_token,
            offset: record.offset,
            total_size: record.spec.total_size,
        })
    }

    fn commit_internal<P: WorkstationProvider, S: TransferSource>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        request: CommitRequest,
        source: Option<&S>,
        sink: &mut impl StagingSink,
    ) -> Result<CompletedTransfer, TransferError> {
        let (
            spec,
            current_offset,
            bound_device,
            bound_attachment,
            bound_continuity,
            bound_identity,
        ) = {
            let record = self
                .transfers
                .get(&request.id)
                .ok_or(TransferError::UnknownTransfer)?;
            if record.spec.direction != request.spec.direction {
                return Err(TransferError::DirectionMismatch);
            }
            record.verify_token(request.token)?;
            (
                record.spec,
                record.offset,
                record.device.clone(),
                record.attachment.clone(),
                record.continuity,
                record.session_identity.clone(),
            )
        };

        // Reauthorize publication live before checking/publishing final destination.
        self.authorize_existing(
            coordinator,
            attachment,
            request.id,
            spec.direction,
            &bound_device,
            &bound_attachment,
            bound_continuity,
            &bound_identity,
            false,
            sink,
        )?;

        if request.spec != spec {
            return Err(classify_spec_mismatch(&spec, &request.spec));
        }
        if current_offset != spec.total_size {
            return Err(TransferError::IncompleteTransfer);
        }
        if let Some(source) = source
            && let Err(err) = verify_source_state(source, &spec)
        {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = sink
            .verify_destination(spec.share, spec.destination, spec.file_version)
            .map_err(map_storage_error)
        {
            self.abort_internal(request.id, sink);
            return Err(err);
        }
        if let Err(err) = verify_staged_offset(sink, request.id, spec.total_size) {
            self.abort_internal(request.id, sink);
            return Err(err);
        }

        // Remove the transfer record now so no delayed commit can ever replay; abort staging on any
        // integrity or commit failure so partial/corrupted destinations are never published.
        let record = self
            .transfers
            .remove(&request.id)
            .ok_or(TransferError::UnknownTransfer)?;
        let actual_digest = finalize_sha256(record.hasher);
        if actual_digest != spec.expected_sha256 {
            sink.abort_staging(request.id);
            return Err(TransferError::IntegrityMismatch);
        }
        let mut validate_seal = || -> Result<(), TransferError> {
            if sink.seal_and_hash(request.id).map_err(map_storage_error)? != actual_digest {
                return Err(TransferError::IntegrityMismatch);
            }
            if let Some(source) = source {
                verify_source_state(source, &spec)?;
            }
            sink.verify_destination(spec.share, spec.destination, spec.file_version)
                .map_err(map_storage_error)?;
            let live = authorize_fresh(coordinator, attachment, spec.direction.action_kind())?;
            if live.continuity != bound_continuity || live.session_identity != bound_identity {
                return Err(TransferError::ContinuityLost);
            }
            Ok(())
        };
        if let Err(error) = validate_seal() {
            sink.abort_staging(request.id);
            return Err(error);
        }
        match sink.commit_staging(request.id, &spec, actual_digest) {
            Ok(committed_version) => Ok(CompletedTransfer {
                id: request.id,
                spec,
                committed_version,
                bytes_transferred: spec.total_size,
                sha256: actual_digest,
            }),
            Err(err) => {
                sink.abort_staging(request.id);
                Err(map_storage_error(err))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn authorize_existing<P: WorkstationProvider>(
        &mut self,
        coordinator: &mut Coordinator<P>,
        attachment: &Attachment,
        id: TransferId,
        direction: TransferDirection,
        bound_device: &str,
        bound_attachment: &Attachment,
        bound_continuity: ActionContinuity,
        bound_identity: &SessionIdentity,
        is_resume: bool,
        sink: &mut impl StagingSink,
    ) -> Result<(), TransferError> {
        let kind = direction.action_kind();
        let terminal_policy_loss = is_terminal_policy_loss(coordinator, bound_device, direction);

        if attachment.device != bound_device {
            if terminal_policy_loss {
                self.abort_internal(id, sink);
            }
            return Err(TransferError::DeviceMismatch);
        }

        if terminal_policy_loss {
            let reason = terminal_loss_error(coordinator, attachment, kind, bound_identity);
            self.abort_internal(id, sink);
            return Err(reason);
        }

        if is_resume {
            if attachment.id == bound_attachment.id {
                return Err(TransferError::FreshAttachmentRequired);
            }
        } else if attachment != bound_attachment {
            // If the fresh attachment is valid on the coordinator, check continuity/identity first
            // so rotated continuity or a restarted workstation aborts staging immediately instead
            // of prompting a doomed resume.
            if let Ok(live) = authorize_live_snapshot(coordinator, attachment, kind) {
                if live.session_identity != *bound_identity {
                    self.abort_internal(id, sink);
                    return Err(TransferError::SessionIdentityChanged);
                }
                if live.continuity != bound_continuity {
                    self.abort_internal(id, sink);
                    return Err(TransferError::ContinuityLost);
                }
                return Err(TransferError::ResumeRequired);
            }
            return Err(TransferError::Coordinator(CoordinatorError::Policy(
                Refusal::StaleAttachment,
            )));
        }

        // Check continuity and identity BEFORE dispatching so an already-rotated continuity
        // produces a crisp `ContinuityLost` / `SessionIdentityChanged` and aborts staging.
        let pre = match authorize_live_snapshot(coordinator, attachment, kind) {
            Ok(pre) => pre,
            Err(err) => {
                if is_terminal_policy_loss(coordinator, bound_device, direction) {
                    self.abort_internal(id, sink);
                }
                return Err(err);
            }
        };
        if pre.session_identity != *bound_identity {
            self.abort_internal(id, sink);
            return Err(TransferError::SessionIdentityChanged);
        }
        if pre.continuity != bound_continuity {
            self.abort_internal(id, sink);
            return Err(TransferError::ContinuityLost);
        }

        // Execute live queue + dispatch through Coordinator so fresh provider isolation evidence
        // is observed for every chunk, resume and publication.
        let post = match dispatch_live_action(coordinator, attachment, kind) {
            Ok(post) => post,
            Err(err) => {
                if is_terminal_policy_loss(coordinator, bound_device, direction) {
                    self.abort_internal(id, sink);
                }
                return Err(err);
            }
        };
        if post.session_identity != *bound_identity {
            self.abort_internal(id, sink);
            return Err(TransferError::SessionIdentityChanged);
        }
        if post.continuity != bound_continuity {
            self.abort_internal(id, sink);
            return Err(TransferError::ContinuityLost);
        }
        Ok(())
    }

    fn abort_internal(&mut self, id: TransferId, sink: &mut impl StagingSink) {
        self.transfers.remove(&id);
        sink.abort_staging(id);
    }
}

/// Sentinel source type used internally by write-only paths.
struct NoSource;

impl TransferSource for NoSource {
    type Reader<'a>
        = io::Empty
    where
        Self: 'a;

    fn stat(&self, _share: ShareId, _source: SourceId) -> Result<ObjectState, StorageError> {
        Err(StorageError::NotFound)
    }

    fn open_at(
        &mut self,
        _share: ShareId,
        _source: SourceId,
        _expected_version: FileVersion,
        _offset: u64,
    ) -> Result<Self::Reader<'_>, StorageError> {
        Err(StorageError::NotFound)
    }
}

fn authorize_fresh<P: WorkstationProvider>(
    coordinator: &mut Coordinator<P>,
    attachment: &Attachment,
    kind: ActionKind,
) -> Result<AuthorizedStep, TransferError> {
    let pre = authorize_live_snapshot(coordinator, attachment, kind)?;
    let post = dispatch_live_action(coordinator, attachment, kind)?;
    if post.session_identity != pre.session_identity {
        return Err(TransferError::SessionIdentityChanged);
    }
    if post.continuity != pre.continuity {
        return Err(TransferError::ContinuityLost);
    }
    Ok(post)
}

fn authorize_live_snapshot<P: WorkstationProvider>(
    coordinator: &Coordinator<P>,
    attachment: &Attachment,
    kind: ActionKind,
) -> Result<AuthorizedStep, TransferError> {
    if coordinator.has_pending_cleanup() {
        return Err(TransferError::Coordinator(CoordinatorError::CleanupPending));
    }
    let owned = coordinator
        .owned_session()
        .ok_or(TransferError::Coordinator(CoordinatorError::NotOwned))?;
    let workstation = coordinator
        .workstation()
        .ok_or(TransferError::Coordinator(CoordinatorError::NotOwned))?;
    if coordinator.phase() != CoordinatorPhase::Active {
        return Err(TransferError::Coordinator(CoordinatorError::Policy(
            phase_refusal(workstation.phase()),
        )));
    }
    if attachment.role != Role::Control {
        return Err(TransferError::Coordinator(CoordinatorError::Policy(
            Refusal::NotPermitted,
        )));
    }
    let continuity = workstation
        .action_continuity(attachment, kind)
        .map_err(|refusal| TransferError::Coordinator(CoordinatorError::Policy(refusal)))?;
    let isolation =
        workstation
            .isolation()
            .ok_or(TransferError::Coordinator(CoordinatorError::Policy(
                Refusal::IsolationLost,
            )))?;
    let session_identity = isolation.identity().clone();
    if owned.identity != session_identity {
        return Err(TransferError::SessionIdentityChanged);
    }
    Ok(AuthorizedStep {
        continuity,
        session_identity,
    })
}

fn dispatch_live_action<P: WorkstationProvider>(
    coordinator: &mut Coordinator<P>,
    attachment: &Attachment,
    kind: ActionKind,
) -> Result<AuthorizedStep, TransferError> {
    let action_id = coordinator
        .queue(attachment, kind)
        .map_err(TransferError::Coordinator)?;
    let dispatched = coordinator
        .dispatch(action_id)
        .map_err(TransferError::Coordinator)?;
    if dispatched != kind {
        return Err(TransferError::DirectionMismatch);
    }
    authorize_live_snapshot(coordinator, attachment, kind)
}

fn is_terminal_policy_loss<P: WorkstationProvider>(
    coordinator: &Coordinator<P>,
    bound_device: &str,
    direction: TransferDirection,
) -> bool {
    let Some(workstation) = coordinator.workstation() else {
        return true;
    };
    if matches!(
        coordinator.phase(),
        CoordinatorPhase::Idle | CoordinatorPhase::Blocked | CoordinatorPhase::Ended
    ) || matches!(workstation.phase(), Phase::Blocked | Phase::Ended)
    {
        return true;
    }
    if let Some(owner) = workstation.owner()
        && owner != bound_device
    {
        return true;
    }
    !device_keeps_direction_grant(workstation, bound_device, direction)
}

fn terminal_loss_error<P: WorkstationProvider>(
    coordinator: &Coordinator<P>,
    attachment: &Attachment,
    kind: ActionKind,
    bound_identity: &SessionIdentity,
) -> TransferError {
    let Some(workstation) = coordinator.workstation() else {
        return TransferError::Coordinator(CoordinatorError::NotOwned);
    };
    if let Some(isolation) = workstation.isolation()
        && isolation.identity() != bound_identity
    {
        return TransferError::SessionIdentityChanged;
    }
    match workstation.action_continuity(attachment, kind) {
        Ok(_) => TransferError::ContinuityLost,
        Err(refusal) => TransferError::Coordinator(CoordinatorError::Policy(refusal)),
    }
}

fn device_keeps_direction_grant(
    workstation: &Workstation,
    device: &str,
    direction: TransferDirection,
) -> bool {
    let Some(perms) = workstation.permissions(device) else {
        return false;
    };
    if perms.viewer.is_none() || !perms.control {
        return false;
    }
    match direction {
        TransferDirection::ReadFromWorkspace => perms.files_read,
        TransferDirection::WriteToWorkspace => perms.files_write,
    }
}

fn phase_refusal(phase: Phase) -> Refusal {
    match phase {
        Phase::Blocked => Refusal::IsolationLost,
        Phase::Active | Phase::Detached | Phase::Ended => Refusal::NotActive,
    }
}

fn verify_source_state(
    source: &impl TransferSource,
    spec: &TransferSpec,
) -> Result<(), TransferError> {
    let state = source
        .stat(spec.share, spec.source)
        .map_err(map_storage_error)?;
    if state.share != spec.share {
        return Err(TransferError::ShareMismatch);
    }
    if state.file_version != spec.file_version {
        return Err(TransferError::VersionMismatch);
    }
    if state.size != spec.total_size {
        return Err(TransferError::SizeMismatch);
    }
    Ok(())
}

fn verify_staged_offset(
    sink: &impl StagingSink,
    id: TransferId,
    expected_offset: u64,
) -> Result<(), TransferError> {
    let actual = sink.staged_len(id).map_err(map_storage_error)?;
    if actual != expected_offset {
        return Err(TransferError::OffsetMismatch);
    }
    Ok(())
}

fn classify_spec_mismatch(expected: &TransferSpec, actual: &TransferSpec) -> TransferError {
    if expected.direction != actual.direction {
        TransferError::DirectionMismatch
    } else if expected.share != actual.share {
        TransferError::ShareMismatch
    } else if expected.file_version != actual.file_version {
        TransferError::VersionMismatch
    } else if expected.total_size != actual.total_size {
        TransferError::SizeMismatch
    } else if expected.expected_sha256 != actual.expected_sha256 {
        TransferError::IntegrityMismatch
    } else {
        TransferError::SpecMismatch
    }
}

fn map_storage_error(err: StorageError) -> TransferError {
    match err {
        StorageError::ShareMismatch => TransferError::ShareMismatch,
        StorageError::VersionMismatch => TransferError::VersionMismatch,
        StorageError::SizeMismatch => TransferError::SizeMismatch,
        StorageError::OffsetMismatch => TransferError::OffsetMismatch,
        StorageError::Interrupted => TransferError::InterruptedWrite,
        other => TransferError::Storage(other),
    }
}

fn read_exact_bounded(reader: &mut impl Read, dst: &mut [u8]) -> Result<(), ()> {
    let mut filled = 0usize;
    let max_reads = dst.len().saturating_add(1);
    for _ in 0..max_reads {
        if filled == dst.len() {
            return Ok(());
        }
        match reader.read(&mut dst[filled..]) {
            Ok(0) => return Err(()),
            Ok(n) if n <= dst.len() - filled => filled += n,
            Ok(_) | Err(_) => return Err(()),
        }
    }
    if filled == dst.len() { Ok(()) } else { Err(()) }
}

fn write_all_bounded(writer: &mut impl Write, data: &[u8]) -> Result<(), ()> {
    let mut written = 0usize;
    let max_writes = data.len().saturating_add(1);
    for _ in 0..max_writes {
        if written == data.len() {
            return Ok(());
        }
        match writer.write(&data[written..]) {
            Ok(0) => return Err(()),
            Ok(n) if n <= data.len() - written => written += n,
            Ok(_) | Err(_) => return Err(()),
        }
    }
    if written == data.len() {
        Ok(())
    } else {
        Err(())
    }
}

fn finalize_sha256(hasher: Sha256) -> Sha256Digest {
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Sha256Digest::new(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, LockPolicy, Permissions, PresentationId,
        provider::{AttachRequest, DeviceSession, StartRequest},
        test_provider::{FakeProvider as TestProvider, SharedProvider},
    };
    use std::io::Cursor;

    fn presentation() -> PresentationId {
        PresentationId::new()
    }

    fn base_identity() -> SessionIdentity {
        SessionIdentity {
            provider: "test-provider".into(),
            session_id: 2,
            account: "S-1-5-21-1000".into(),
            logon_id: 77,
            desktop: "WinSta0\\Default".into(),
            worker_pid: 4242,
            worker_created: 99,
        }
    }

    fn full_file_grant(presentation: PresentationId) -> Permissions {
        Permissions {
            viewer: Some(presentation),
            control: true,
            files_read: true,
            files_write: true,
            ..Permissions::default()
        }
    }

    fn viewer_grant(presentation: PresentationId) -> Permissions {
        Permissions {
            viewer: Some(presentation),
            ..Permissions::default()
        }
    }

    #[derive(Clone)]
    struct StoredObject {
        share: ShareId,
        version: FileVersion,
        bytes: Vec<u8>,
    }

    struct MemorySource {
        objects: BTreeMap<(ShareId, SourceId), StoredObject>,
        interrupt_next_read_after: Option<usize>,
    }

    impl MemorySource {
        fn new() -> Self {
            Self {
                objects: BTreeMap::new(),
                interrupt_next_read_after: None,
            }
        }

        fn insert(
            &mut self,
            share: ShareId,
            source: SourceId,
            version: FileVersion,
            bytes: Vec<u8>,
        ) {
            self.objects.insert(
                (share, source),
                StoredObject {
                    share,
                    version,
                    bytes,
                },
            );
        }
    }

    struct FaultingReader<'a> {
        inner: Cursor<&'a [u8]>,
        fail_after: Option<usize>,
        read_so_far: usize,
    }

    impl Read for FaultingReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(limit) = self.fail_after {
                if self.read_so_far >= limit {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "simulated read interruption",
                    ));
                }
                let allowed = (limit - self.read_so_far).min(buf.len());
                let n = self.inner.read(&mut buf[..allowed])?;
                self.read_so_far += n;
                return Ok(n);
            }
            self.inner.read(buf)
        }
    }

    impl TransferSource for MemorySource {
        type Reader<'a> = FaultingReader<'a>;

        fn stat(&self, share: ShareId, source: SourceId) -> Result<ObjectState, StorageError> {
            let obj = self
                .objects
                .get(&(share, source))
                .ok_or(StorageError::NotFound)?;
            Ok(ObjectState {
                share: obj.share,
                file_version: obj.version,
                size: obj.bytes.len() as u64,
            })
        }

        fn open_at(
            &mut self,
            share: ShareId,
            source: SourceId,
            expected_version: FileVersion,
            offset: u64,
        ) -> Result<Self::Reader<'_>, StorageError> {
            let fail_after = self.interrupt_next_read_after.take();
            let obj = self
                .objects
                .get(&(share, source))
                .ok_or(StorageError::NotFound)?;
            if obj.share != share {
                return Err(StorageError::ShareMismatch);
            }
            if obj.version != expected_version {
                return Err(StorageError::VersionMismatch);
            }
            let start = usize::try_from(offset).map_err(|_| StorageError::OffsetMismatch)?;
            if start > obj.bytes.len() {
                return Err(StorageError::OffsetMismatch);
            }
            Ok(FaultingReader {
                inner: Cursor::new(&obj.bytes[start..]),
                fail_after,
                read_so_far: 0,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct PublishedFile {
        version: FileVersion,
        bytes: Vec<u8>,
        sha256: Sha256Digest,
    }

    #[derive(Clone, Copy)]
    enum WriteFault {
        InterruptAfter(usize),
        WriteZero,
    }

    struct MemorySink {
        expected_versions: BTreeMap<(ShareId, DestinationId), FileVersion>,
        staged: BTreeMap<TransferId, Vec<u8>>,
        published: BTreeMap<(ShareId, DestinationId), PublishedFile>,
        next_write_fault: Option<WriteFault>,
        aborted_count: usize,
    }

    impl MemorySink {
        fn new() -> Self {
            Self {
                expected_versions: BTreeMap::new(),
                staged: BTreeMap::new(),
                published: BTreeMap::new(),
                next_write_fault: None,
                aborted_count: 0,
            }
        }

        fn register_destination(
            &mut self,
            share: ShareId,
            destination: DestinationId,
            version: FileVersion,
        ) {
            self.expected_versions.insert((share, destination), version);
        }

        fn published(&self, share: ShareId, destination: DestinationId) -> Option<&PublishedFile> {
            self.published.get(&(share, destination))
        }

        fn staged_count(&self) -> usize {
            self.staged.len()
        }
    }

    struct FaultingWriter<'a> {
        buf: &'a mut Vec<u8>,
        fault: Option<WriteFault>,
        written_so_far: usize,
    }

    impl Write for FaultingWriter<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            match self.fault {
                Some(WriteFault::WriteZero) => Ok(0),
                Some(WriteFault::InterruptAfter(limit)) => {
                    if self.written_so_far >= limit {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "simulated sink write interruption",
                        ));
                    }
                    let take = (limit - self.written_so_far).min(data.len());
                    self.buf.extend_from_slice(&data[..take]);
                    self.written_so_far += take;
                    Ok(take)
                }
                None => {
                    self.buf.extend_from_slice(data);
                    Ok(data.len())
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl StagingSink for MemorySink {
        type Writer<'a> = FaultingWriter<'a>;

        fn verify_destination(
            &self,
            share: ShareId,
            destination: DestinationId,
            expected_version: FileVersion,
        ) -> Result<(), StorageError> {
            let current = self
                .expected_versions
                .get(&(share, destination))
                .copied()
                .ok_or(StorageError::NotFound)?;
            if current != expected_version {
                return Err(StorageError::VersionMismatch);
            }
            Ok(())
        }

        fn open_staging(
            &mut self,
            transfer_id: TransferId,
            spec: &TransferSpec,
        ) -> Result<(), StorageError> {
            self.verify_destination(spec.share, spec.destination, spec.file_version)?;
            self.staged.insert(transfer_id, Vec::new());
            Ok(())
        }

        fn staged_len(&self, transfer_id: TransferId) -> Result<u64, StorageError> {
            self.staged
                .get(&transfer_id)
                .map(|buf| buf.len() as u64)
                .ok_or(StorageError::NotFound)
        }

        fn seal_and_hash(&mut self, transfer_id: TransferId) -> Result<Sha256Digest, StorageError> {
            self.staged
                .get(&transfer_id)
                .map(|data| Sha256Digest::of_slice(data))
                .ok_or(StorageError::NotFound)
        }

        fn open_staging_writer(
            &mut self,
            transfer_id: TransferId,
            expected_offset: u64,
        ) -> Result<Self::Writer<'_>, StorageError> {
            let fault = self.next_write_fault.take();
            let buf = self
                .staged
                .get_mut(&transfer_id)
                .ok_or(StorageError::NotFound)?;
            if buf.len() as u64 != expected_offset {
                return Err(StorageError::OffsetMismatch);
            }
            Ok(FaultingWriter {
                buf,
                fault,
                written_so_far: 0,
            })
        }

        fn commit_staging(
            &mut self,
            transfer_id: TransferId,
            spec: &TransferSpec,
            verified_sha256: Sha256Digest,
        ) -> Result<FileVersion, StorageError> {
            self.verify_destination(spec.share, spec.destination, spec.file_version)?;
            let bytes = self
                .staged
                .remove(&transfer_id)
                .ok_or(StorageError::NotFound)?;
            if bytes.len() as u64 != spec.total_size {
                return Err(StorageError::SizeMismatch);
            }
            let next_version = FileVersion::new(
                spec.file_version
                    .get()
                    .checked_add(1)
                    .ok_or_else(|| StorageError::failed("version overflow"))?,
            )
            .map_err(|_| StorageError::VersionMismatch)?;
            self.expected_versions
                .insert((spec.share, spec.destination), next_version);
            self.published.insert(
                (spec.share, spec.destination),
                PublishedFile {
                    version: next_version,
                    bytes,
                    sha256: verified_sha256,
                },
            );
            Ok(next_version)
        }

        fn abort_staging(&mut self, transfer_id: TransferId) {
            if self.staged.remove(&transfer_id).is_some() {
                self.aborted_count += 1;
            }
        }
    }

    fn start_coordinator(
        device: &str,
        presentation: PresentationId,
        grant: Permissions,
    ) -> (Coordinator<TestProvider>, Attachment) {
        let mut coordinator = Coordinator::new(TestProvider::new().with_identity(base_identity()));
        let live = coordinator
            .start(StartRequest {
                device: DeviceSession::new(device, true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation,
                grant,
                lock_policy: LockPolicy::DisconnectOnLock,
            })
            .expect("start coordinator");
        (coordinator, live.attachment)
    }

    fn spec_for(direction: TransferDirection, payload: &[u8]) -> TransferSpec {
        TransferSpec {
            direction,
            share: ShareId::new(10).unwrap(),
            source: SourceId::new(20).unwrap(),
            destination: DestinationId::new(30).unwrap(),
            file_version: FileVersion::new(1).unwrap(),
            total_size: payload.len() as u64,
            expected_sha256: Sha256Digest::of_slice(payload),
        }
    }

    fn small_limits() -> TransferLimits {
        TransferLimits {
            max_chunk_bytes: 16,
            max_transfer_bytes: 1024,
            max_active_transfers: 4,
        }
    }

    fn chunk_req(id: TransferId, token: TransferToken, offset: u64, size: usize) -> ChunkRequest {
        ChunkRequest {
            id,
            token,
            offset,
            size,
        }
    }

    fn commit_req(id: TransferId, token: TransferToken, spec: TransferSpec) -> CommitRequest {
        CommitRequest { id, token, spec }
    }

    fn resume_req(
        id: TransferId,
        token: TransferToken,
        spec: TransferSpec,
        expected_offset: u64,
    ) -> ResumeRequest {
        ResumeRequest {
            id,
            token,
            spec,
            expected_offset,
        }
    }

    fn attach_req(device: &str, role: Role, presentation: PresentationId) -> AttachRequest {
        AttachRequest {
            device: DeviceSession::new(device, true, true),
            role,
            path: AccessPath::Lan,
            presentation,
        }
    }

    struct StagedFixture {
        pres: PresentationId,
        coord: Coordinator<TestProvider>,
        att: Attachment,
        spec: TransferSpec,
        sink: MemorySink,
        engine: TransferEngine,
    }

    impl StagedFixture {
        fn new(
            device: &str,
            direction: TransferDirection,
            payload: &[u8],
            grant: impl FnOnce(PresentationId) -> Permissions,
            engine: TransferEngine,
        ) -> Self {
            let pres = presentation();
            let (coord, att) = start_coordinator(device, pres, grant(pres));
            let spec = spec_for(direction, payload);
            let mut sink = MemorySink::new();
            sink.register_destination(spec.share, spec.destination, spec.file_version);
            Self {
                pres,
                coord,
                att,
                spec,
                sink,
                engine,
            }
        }

        fn write(device: &str, payload: &[u8]) -> Self {
            Self::new(
                device,
                TransferDirection::WriteToWorkspace,
                payload,
                full_file_grant,
                TransferEngine::new(small_limits()).unwrap(),
            )
        }

        fn write_with_engine(device: &str, payload: &[u8], engine: TransferEngine) -> Self {
            Self::new(
                device,
                TransferDirection::WriteToWorkspace,
                payload,
                full_file_grant,
                engine,
            )
        }

        fn write_with_grant(
            device: &str,
            payload: &[u8],
            grant: impl FnOnce(PresentationId) -> Permissions,
        ) -> Self {
            Self::new(
                device,
                TransferDirection::WriteToWorkspace,
                payload,
                grant,
                TransferEngine::new(small_limits()).unwrap(),
            )
        }

        fn read(device: &str, payload: &[u8]) -> (Self, MemorySource) {
            let fx = Self::new(
                device,
                TransferDirection::ReadFromWorkspace,
                payload,
                full_file_grant,
                TransferEngine::new(small_limits()).unwrap(),
            );
            let mut source = MemorySource::new();
            source.insert(
                fx.spec.share,
                fx.spec.source,
                fx.spec.file_version,
                payload.to_vec(),
            );
            (fx, source)
        }
    }

    #[test]
    fn write_multi_chunk_and_commit_publishes_only_after_sha256_and_reauth() {
        let payload = b"workstation-resumable-write-payload-42-bytes";
        let mut fx = StagedFixture::write("dev-a", payload);
        let spec = fx.spec;

        let handle = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        assert_eq!(handle.offset, 0);
        assert_eq!(fx.sink.staged_count(), 1);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());

        let mut token = handle.token;
        let mut offset = 0usize;
        while offset < payload.len() {
            let chunk_len = (payload.len() - offset).min(16);
            let mut reader = Cursor::new(&payload[offset..offset + chunk_len]);
            let receipt = fx
                .engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(handle.id, token, offset as u64, chunk_len),
                    &mut reader,
                    &mut fx.sink,
                )
                .unwrap();
            offset += chunk_len;
            token = receipt.next_token;
            assert_eq!(receipt.offset, offset as u64);
            assert_eq!(receipt.remaining, (payload.len() - offset) as u64);
            // Final destination must remain unpublished even once all bytes are staged.
            assert!(fx.sink.published(spec.share, spec.destination).is_none());
        }

        let committed = fx
            .engine
            .commit_write(
                &mut fx.coord,
                &fx.att,
                commit_req(handle.id, token, spec),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(committed.committed_version, FileVersion::new(2).unwrap());
        assert_eq!(committed.bytes_transferred, payload.len() as u64);
        assert_eq!(committed.sha256, spec.expected_sha256);
        assert_eq!(fx.engine.active_count(), 0);
        assert_eq!(fx.sink.staged_count(), 0);

        let published = fx.sink.published(spec.share, spec.destination).unwrap();
        assert_eq!(published.bytes, payload);
        assert_eq!(published.version, FileVersion::new(2).unwrap());
        assert_eq!(published.sha256, spec.expected_sha256);
    }

    #[test]
    fn read_multi_chunk_and_commit_streams_from_workspace_to_device_sink() {
        let payload = b"workspace-source-bytes-streamed-to-device-safely";
        let (mut fx, mut source) = StagedFixture::read("dev-a", payload);
        let spec = fx.spec;

        let handle = fx
            .engine
            .begin_read(&mut fx.coord, &fx.att, spec, &source, &mut fx.sink)
            .unwrap();
        let mut token = handle.token;
        let mut offset = 0usize;
        while offset < payload.len() {
            let chunk_len = (payload.len() - offset).min(16);
            let receipt = fx
                .engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(handle.id, token, offset as u64, chunk_len),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap();
            offset += chunk_len;
            token = receipt.next_token;
            assert!(fx.sink.published(spec.share, spec.destination).is_none());
        }

        let committed = fx
            .engine
            .commit_read(
                &mut fx.coord,
                &fx.att,
                commit_req(handle.id, token, spec),
                &source,
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(committed.bytes_transferred, payload.len() as u64);
        assert_eq!(
            fx.sink
                .published(spec.share, spec.destination)
                .unwrap()
                .bytes,
            payload
        );
    }

    #[test]
    fn disconnect_and_same_device_resume_completes_write_and_read() {
        let payload = b"resume-across-clean-same-device-disconnect-ok";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (pres, write_spec) = (fx.pres, fx.spec);

        let h1 = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, write_spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h1.id, h1.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();

        // Clean disconnect keeps staging paused while blocking stale attachment use.
        fx.coord.disconnect("dev-a").unwrap();
        let stale_err = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h1.id, r1.next_token, 16, 16),
                &mut Cursor::new(&payload[16..32]),
                &mut fx.sink,
            )
            .unwrap_err();
        assert_eq!(
            stale_err,
            TransferError::Coordinator(CoordinatorError::Policy(Refusal::NotActive))
        );
        assert_eq!(fx.sink.staged_count(), 1);

        // Same device reconnects with a fresh attachment.
        let att2 = fx
            .coord
            .resume(attach_req("dev-a", Role::Control, pres))
            .unwrap()
            .attachment;

        // Must explicitly resume before sending chunks on the fresh attachment.
        let must_resume = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(h1.id, r1.next_token, 16, 16),
                &mut Cursor::new(&payload[16..32]),
                &mut fx.sink,
            )
            .unwrap_err();
        assert_eq!(must_resume, TransferError::ResumeRequired);

        // Reusing the old attachment for resume is rejected.
        let stale_resume = fx
            .engine
            .resume_write(
                &mut fx.coord,
                &fx.att,
                resume_req(h1.id, r1.next_token, write_spec, 16),
                &mut fx.sink,
            )
            .unwrap_err();
        assert_eq!(stale_resume, TransferError::FreshAttachmentRequired);

        let resumed = fx
            .engine
            .resume_write(
                &mut fx.coord,
                &att2,
                resume_req(h1.id, r1.next_token, write_spec, 16),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(resumed.offset, 16);

        // Pre-disconnect token is now retired and rejected as stale.
        let delayed = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(h1.id, r1.next_token, 16, 16),
                &mut Cursor::new(&payload[16..32]),
                &mut fx.sink,
            )
            .unwrap_err();
        assert_eq!(delayed, TransferError::StaleToken);

        let r2 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(h1.id, resumed.token, 16, 16),
                &mut Cursor::new(&payload[16..32]),
                &mut fx.sink,
            )
            .unwrap();
        let rem = payload.len() - 32;
        let r3 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(h1.id, r2.next_token, 32, rem),
                &mut Cursor::new(&payload[32..]),
                &mut fx.sink,
            )
            .unwrap();
        fx.engine
            .commit_write(
                &mut fx.coord,
                &att2,
                commit_req(h1.id, r3.next_token, write_spec),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.sink
                .published(write_spec.share, write_spec.destination)
                .unwrap()
                .bytes,
            payload
        );

        // Exercise same-device resume on FilesRead as well.
        let read_spec = TransferSpec {
            direction: TransferDirection::ReadFromWorkspace,
            share: ShareId::new(11).unwrap(),
            source: SourceId::new(21).unwrap(),
            destination: DestinationId::new(31).unwrap(),
            file_version: FileVersion::new(5).unwrap(),
            total_size: payload.len() as u64,
            expected_sha256: Sha256Digest::of_slice(payload),
        };
        let mut source = MemorySource::new();
        source.insert(
            read_spec.share,
            read_spec.source,
            read_spec.file_version,
            payload.to_vec(),
        );
        fx.sink.register_destination(
            read_spec.share,
            read_spec.destination,
            read_spec.file_version,
        );

        let rh1 = fx
            .engine
            .begin_read(&mut fx.coord, &att2, read_spec, &source, &mut fx.sink)
            .unwrap();
        let rr1 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(rh1.id, rh1.token, 0, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        fx.coord.disconnect("dev-a").unwrap();
        let att3 = fx
            .coord
            .resume(attach_req("dev-a", Role::Control, pres))
            .unwrap()
            .attachment;
        let rh2 = fx
            .engine
            .resume_read(
                &mut fx.coord,
                &att3,
                resume_req(rh1.id, rr1.next_token, read_spec, 16),
                &source,
                &mut fx.sink,
            )
            .unwrap();
        let rr2 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &att3,
                chunk_req(rh1.id, rh2.token, 16, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        let rr3 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &att3,
                chunk_req(rh1.id, rr2.next_token, 32, payload.len() - 32),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        fx.engine
            .commit_read(
                &mut fx.coord,
                &att3,
                commit_req(rh1.id, rr3.next_token, read_spec),
                &source,
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.sink
                .published(read_spec.share, read_spec.destination)
                .unwrap()
                .bytes,
            payload
        );
    }

    #[test]
    fn zero_byte_file_transfers_and_verifies_sha256_and_reauth() {
        let mut fx =
            StagedFixture::write_with_engine("dev-a", b"", TransferEngine::with_default_limits());
        let spec = fx.spec;

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let committed = fx
            .engine
            .commit_write(
                &mut fx.coord,
                &fx.att,
                commit_req(h.id, h.token, spec),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(committed.bytes_transferred, 0);
        assert!(
            fx.sink
                .published(spec.share, spec.destination)
                .unwrap()
                .bytes
                .is_empty()
        );
    }

    #[test]
    fn dropping_unrelated_file_direction_grant_preserves_other_direction() {
        let payload = b"read-only-survives-write-drop";
        let (mut fx, mut source) = StagedFixture::read("dev-a", payload);
        let spec = fx.spec;

        let h = fx
            .engine
            .begin_read(&mut fx.coord, &fx.att, spec, &source, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();

        // Remove files_write while keeping files_read.
        let mut read_only = full_file_grant(fx.pres);
        read_only.files_write = false;
        fx.coord.grant("dev-a", read_only).unwrap();

        let r2 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, r1.next_token, 16, payload.len() - 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        fx.engine
            .commit_read(
                &mut fx.coord,
                &fx.att,
                commit_req(h.id, r2.next_token, spec),
                &source,
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.sink
                .published(spec.share, spec.destination)
                .unwrap()
                .bytes,
            payload
        );
    }

    #[test]
    fn forged_and_delayed_tokens_are_rejected_without_corrupting_transfer() {
        let payload = b"0123456789abcdef0123456789abcdef";
        let mut fx = StagedFixture::write("dev-a", payload);
        let spec = fx.spec;

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let forged = TransferToken::from_bytes([0x5A; 32]);
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h.id, forged, 0, 16),
                    &mut Cursor::new(&payload[..16]),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InvalidToken
        );

        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();

        // Delayed initial token is rejected as stale.
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h.id, h.token, 16, 16),
                    &mut Cursor::new(&payload[16..]),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::StaleToken
        );

        // Legitimate transfer still completes cleanly after rejected forged/delayed attempts.
        let r2 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, r1.next_token, 16, 16),
                &mut Cursor::new(&payload[16..]),
                &mut fx.sink,
            )
            .unwrap();
        fx.engine
            .commit_write(
                &mut fx.coord,
                &fx.att,
                commit_req(h.id, r2.next_token, spec),
                &mut fx.sink,
            )
            .unwrap();

        // Replaying commit after completion fails.
        assert_eq!(
            fx.engine
                .commit_write(
                    &mut fx.coord,
                    &fx.att,
                    commit_req(h.id, r2.next_token, spec),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::UnknownTransfer
        );
    }

    #[test]
    fn handoff_and_intervening_owner_block_resume_even_if_original_device_returns() {
        let payload = b"never-resume-after-handoff-or-intervening-owner";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (pres, spec) = (fx.pres, fx.spec);
        fx.coord.grant("dev-b", full_file_grant(pres)).unwrap();

        // Case 1: Handoff to dev-b; dev-b cannot hijack dev-a's transfer even with stolen token.
        let h1 = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h1.id, h1.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();
        let att_b = fx
            .coord
            .handoff_control(&fx.att, attach_req("dev-b", Role::Control, pres))
            .unwrap()
            .attachment;
        assert_eq!(
            fx.engine
                .resume_write(
                    &mut fx.coord,
                    &att_b,
                    resume_req(h1.id, r1.next_token, spec, 16),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::DeviceMismatch
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());

        // Case 2: dev-b starts a transfer, hands off to dev-a, then dev-b regains control.
        // Because dev-a was an intervening owner, dev-b's continuity rotated and resume is denied.
        let h2 = fx
            .engine
            .begin_write(&mut fx.coord, &att_b, spec, &mut fx.sink)
            .unwrap();
        let r2 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att_b,
                chunk_req(h2.id, h2.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();
        let att_a2 = fx
            .coord
            .handoff_control(&att_b, attach_req("dev-a", Role::Control, pres))
            .unwrap()
            .attachment;
        let att_b2 = fx
            .coord
            .handoff_control(&att_a2, attach_req("dev-b", Role::Control, pres))
            .unwrap()
            .attachment;
        assert_eq!(
            fx.engine
                .resume_write(
                    &mut fx.coord,
                    &att_b2,
                    resume_req(h2.id, r2.next_token, spec, 16),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ContinuityLost
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn revoke_and_regrant_blocks_resume_and_discards_staging() {
        let payload = b"revoked-transfer-must-not-resume";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (pres, spec) = (fx.pres, fx.spec);

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();

        fx.coord.revoke("dev-a").unwrap();
        fx.coord.grant("dev-a", full_file_grant(pres)).unwrap();
        let att2 = fx
            .coord
            .resume(attach_req("dev-a", Role::Control, pres))
            .unwrap()
            .attachment;

        assert_eq!(
            fx.engine
                .resume_write(
                    &mut fx.coord,
                    &att2,
                    resume_req(h.id, r1.next_token, spec, 16),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ContinuityLost
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn file_grant_loss_before_final_commit_blocks_publication_even_if_regranted() {
        let payload = b"sixteen-byte-msg";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (pres, spec) = (fx.pres, fx.spec);

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(payload),
                &mut fx.sink,
            )
            .unwrap();

        // Drop files_write and immediately restore it before commit.
        let mut no_write = full_file_grant(pres);
        no_write.files_write = false;
        fx.coord.grant("dev-a", no_write).unwrap();
        fx.coord.grant("dev-a", full_file_grant(pres)).unwrap();

        assert_eq!(
            fx.engine
                .commit_write(
                    &mut fx.coord,
                    &fx.att,
                    commit_req(h.id, r1.next_token, spec),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ContinuityLost
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn isolation_loss_recovery_and_workstation_restart_block_resume() {
        let payload = b"isolation-loss-and-restart-deny-resume";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (pres, spec) = (fx.pres, fx.spec);

        let h1 = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h1.id, h1.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();

        fx.coord.provider_lost().unwrap();
        let att2 = fx
            .coord
            .recover(attach_req("dev-a", Role::Control, pres))
            .unwrap()
            .attachment;

        assert_eq!(
            fx.engine
                .resume_write(
                    &mut fx.coord,
                    &att2,
                    resume_req(h1.id, r1.next_token, spec, 16),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ContinuityLost
        );
        assert_eq!(fx.sink.staged_count(), 0);

        // Now test a brand-new workstation restart on a second coordinator with identical worker.
        let h2 = fx
            .engine
            .begin_write(&mut fx.coord, &att2, spec, &mut fx.sink)
            .unwrap();
        let r2 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(h2.id, h2.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();
        let (mut restarted_coord, restarted_att) =
            start_coordinator("dev-a", pres, full_file_grant(pres));
        assert_eq!(
            fx.engine
                .resume_write(
                    &mut restarted_coord,
                    &restarted_att,
                    resume_req(h2.id, r2.next_token, spec, 16),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ContinuityLost
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn cross_coordinator_commit_aborts_staging_with_continuity_lost() {
        let payload = b"sixteen-byte-msg";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (mut coord2, att2) = start_coordinator("dev-a", fx.pres, full_file_grant(fx.pres));
        let spec = fx.spec;

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(payload),
                &mut fx.sink,
            )
            .unwrap();

        // Presenting coord1's transfer to restarted coord2 fails immediately with ContinuityLost.
        assert_eq!(
            fx.engine
                .commit_write(
                    &mut coord2,
                    &att2,
                    commit_req(h.id, r1.next_token, spec),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ContinuityLost
        );
        assert_eq!(fx.engine.active_count(), 0);
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn disconnect_with_viewer_present_allows_same_device_readmit_and_resume() {
        let payload = b"0123456789abcdef0123456789abcdef";
        let mut fx = StagedFixture::write("dev-a", payload);
        let (pres, spec) = (fx.pres, fx.spec);
        fx.coord.grant("viewer-1", viewer_grant(pres)).unwrap();
        let _viewer = fx
            .coord
            .admit(attach_req("viewer-1", Role::Viewer, pres))
            .unwrap();

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(&payload[..16]),
                &mut fx.sink,
            )
            .unwrap();

        // Controller disconnects while viewer stays attached (coordinator remains Active, owner None).
        fx.coord.disconnect("dev-a").unwrap();
        assert_eq!(fx.coord.phase(), CoordinatorPhase::Active);

        // Same device re-admits as controller and explicitly resumes.
        let att2 = fx
            .coord
            .admit(attach_req("dev-a", Role::Control, pres))
            .unwrap();
        let resumed = fx
            .engine
            .resume_write(
                &mut fx.coord,
                &att2,
                resume_req(h.id, r1.next_token, spec, 16),
                &mut fx.sink,
            )
            .unwrap();
        let r2 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &att2,
                chunk_req(h.id, resumed.token, 16, 16),
                &mut Cursor::new(&payload[16..]),
                &mut fx.sink,
            )
            .unwrap();
        fx.engine
            .commit_write(
                &mut fx.coord,
                &att2,
                commit_req(h.id, r2.next_token, spec),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.sink
                .published(spec.share, spec.destination)
                .unwrap()
                .bytes,
            payload
        );
    }

    #[test]
    fn read_source_mutation_or_tampering_blocks_chunk_and_final_commit() {
        let payload = b"0123456789abcdef0123456789abcdef";
        let (mut fx, mut source) = StagedFixture::read("dev-a", payload);
        let spec = fx.spec;

        // 1) Source version changes between chunk 1 and chunk 2 -> read_chunk fails & aborts staging.
        let h1 = fx
            .engine
            .begin_read(&mut fx.coord, &fx.att, spec, &source, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h1.id, h1.token, 0, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        source.insert(
            spec.share,
            spec.source,
            FileVersion::new(2).unwrap(),
            payload.to_vec(),
        );
        assert_eq!(
            fx.engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h1.id, r1.next_token, 16, 16),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::VersionMismatch
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());

        // 2) Source bytes silently altered without bumping version -> commit_read fails SHA-256 check.
        let mut tampered = payload.to_vec();
        tampered[20] ^= 0xFF;
        source.insert(spec.share, spec.source, spec.file_version, tampered);
        let h2 = fx
            .engine
            .begin_read(&mut fx.coord, &fx.att, spec, &source, &mut fx.sink)
            .unwrap();
        let c1 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h2.id, h2.token, 0, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        let c2 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h2.id, c1.next_token, 16, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.engine
                .commit_read(
                    &mut fx.coord,
                    &fx.att,
                    commit_req(h2.id, c2.next_token, spec),
                    &source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::IntegrityMismatch
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn cross_transfer_token_direction_mismatch_and_debug_redaction() {
        let payload = b"sixteen-byte-msg";
        let mut fx = StagedFixture::write("dev-a", payload);
        let spec_a = fx.spec;
        let spec_b = TransferSpec {
            destination: DestinationId::new(31).unwrap(),
            ..spec_a
        };
        fx.sink
            .register_destination(spec_b.share, spec_b.destination, spec_b.file_version);

        let ha = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec_a, &mut fx.sink)
            .unwrap();
        let hb = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec_b, &mut fx.sink)
            .unwrap();

        // Debug output never reveals raw token bytes.
        let dbg = format!("{:?}", ha.token);
        assert_eq!(dbg, "TransferToken([REDACTED])");

        // Token from transfer B is rejected when presented for transfer A.
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(ha.id, hb.token, 0, 16),
                    &mut Cursor::new(payload),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InvalidToken
        );

        // Direction mismatch is rejected cleanly.
        let mut source = MemorySource::new();
        assert_eq!(
            fx.engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(ha.id, ha.token, 0, 16),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::DirectionMismatch
        );
    }

    #[test]
    fn live_worker_logon_change_during_commit_dispatch_blocks_and_aborts_staging() {
        use std::sync::{Arc, Mutex};

        let pres = presentation();
        let state = Arc::new(Mutex::new(
            TestProvider::new().with_identity(base_identity()),
        ));
        let mut coord = Coordinator::new(SharedProvider(Arc::clone(&state)));
        let att = coord
            .start(StartRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
                grant: full_file_grant(pres),
                lock_policy: LockPolicy::DisconnectOnLock,
            })
            .unwrap()
            .attachment;

        let payload = b"sixteen-byte-msg";
        let spec = spec_for(TransferDirection::WriteToWorkspace, payload);
        let mut sink = MemorySink::new();
        sink.register_destination(spec.share, spec.destination, spec.file_version);
        let mut engine = TransferEngine::new(small_limits()).unwrap();

        let h = engine
            .begin_write(&mut coord, &att, spec, &mut sink)
            .unwrap();
        let r1 = engine
            .write_chunk(
                &mut coord,
                &att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(payload),
                &mut sink,
            )
            .unwrap();

        // Worker logon/PID mutates right before final publication.
        let mut changed = base_identity();
        changed.logon_id = 999;
        changed.worker_pid = 7777;
        state.lock().unwrap().next_observe_identity = Some(changed);

        let err = engine
            .commit_write(
                &mut coord,
                &att,
                commit_req(h.id, r1.next_token, spec),
                &mut sink,
            )
            .unwrap_err();
        assert_eq!(
            err,
            TransferError::Coordinator(CoordinatorError::Policy(Refusal::IsolationLost))
        );
        assert_eq!(coord.phase(), CoordinatorPhase::Blocked);
        assert_eq!(sink.staged_count(), 0);
        assert!(sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn viewer_and_ungranted_controller_are_denied_and_cannot_hijack() {
        let payload = b"protected-bytes!";
        let mut fx = StagedFixture::write_with_grant("dev-a", payload, |pres| {
            let mut no_files = full_file_grant(pres);
            no_files.files_read = false;
            no_files.files_write = false;
            no_files
        });
        let (pres, write_spec) = (fx.pres, fx.spec);
        fx.coord.grant("viewer-1", viewer_grant(pres)).unwrap();
        let viewer = fx
            .coord
            .admit(attach_req("viewer-1", Role::Viewer, pres))
            .unwrap();

        let read_spec = spec_for(TransferDirection::ReadFromWorkspace, payload);
        let mut source = MemorySource::new();
        source.insert(
            read_spec.share,
            read_spec.source,
            read_spec.file_version,
            payload.to_vec(),
        );

        assert_eq!(
            fx.engine
                .begin_write(&mut fx.coord, &fx.att, write_spec, &mut fx.sink)
                .unwrap_err(),
            TransferError::Coordinator(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        assert_eq!(
            fx.engine
                .begin_read(&mut fx.coord, &fx.att, read_spec, &source, &mut fx.sink)
                .unwrap_err(),
            TransferError::Coordinator(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        assert_eq!(
            fx.engine
                .begin_write(&mut fx.coord, &viewer, write_spec, &mut fx.sink)
                .unwrap_err(),
            TransferError::Coordinator(CoordinatorError::Policy(Refusal::NotPermitted))
        );

        // Grant dev-a files_write and confirm viewer cannot hijack or abort dev-a's active transfer.
        fx.coord.grant("dev-a", full_file_grant(pres)).unwrap();
        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, write_spec, &mut fx.sink)
            .unwrap();
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &viewer,
                    chunk_req(h.id, h.token, 0, 16),
                    &mut Cursor::new(payload),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::DeviceMismatch
        );
        // Active transfer for dev-a stays intact and can still complete.
        assert_eq!(fx.engine.active_count(), 1);
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(payload),
                &mut fx.sink,
            )
            .unwrap();
        fx.engine
            .commit_write(
                &mut fx.coord,
                &fx.att,
                commit_req(h.id, r1.next_token, write_spec),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.sink
                .published(write_spec.share, write_spec.destination)
                .unwrap()
                .bytes,
            payload
        );
    }

    #[test]
    fn identity_version_size_and_offset_mismatches_are_denied() {
        let payload = b"0123456789abcdef0123456789abcdef";
        let (mut fx, mut source) = StagedFixture::read("dev-a", payload);
        let (pres, read_spec) = (fx.pres, fx.spec);

        let h = fx
            .engine
            .begin_read(&mut fx.coord, &fx.att, read_spec, &source, &mut fx.sink)
            .unwrap();

        // Bounds & offset checks.
        assert_eq!(
            fx.engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h.id, h.token, 0, 0),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InvalidChunkSize
        );
        assert_eq!(
            fx.engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h.id, h.token, 0, 17),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InvalidChunkSize
        );
        assert_eq!(
            fx.engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h.id, h.token, 4, 16),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::OffsetMismatch
        );

        let r1 = fx
            .engine
            .read_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut source,
                &mut fx.sink,
            )
            .unwrap();

        // Disconnect and reconnect cleanly, then test mismatched resume specs/offsets.
        fx.coord.disconnect("dev-a").unwrap();
        let att2 = fx
            .coord
            .resume(attach_req("dev-a", Role::Control, pres))
            .unwrap()
            .attachment;

        let wrong_share = TransferSpec {
            share: ShareId::new(999).unwrap(),
            ..read_spec
        };
        assert_eq!(
            fx.engine
                .resume_read(
                    &mut fx.coord,
                    &att2,
                    resume_req(h.id, r1.next_token, wrong_share, 16),
                    &source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::ShareMismatch
        );
        let wrong_version = TransferSpec {
            file_version: FileVersion::new(9).unwrap(),
            ..read_spec
        };
        assert_eq!(
            fx.engine
                .resume_read(
                    &mut fx.coord,
                    &att2,
                    resume_req(h.id, r1.next_token, wrong_version, 16),
                    &source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::VersionMismatch
        );
        assert_eq!(
            fx.engine
                .resume_read(
                    &mut fx.coord,
                    &att2,
                    resume_req(h.id, r1.next_token, read_spec, 8),
                    &source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::OffsetMismatch
        );

        // Mutate the backing workspace source file version mid-transfer -> resume denied & staging aborted.
        source.insert(
            read_spec.share,
            read_spec.source,
            FileVersion::new(2).unwrap(),
            payload.to_vec(),
        );
        assert_eq!(
            fx.engine
                .resume_read(
                    &mut fx.coord,
                    &att2,
                    resume_req(h.id, r1.next_token, read_spec, 16),
                    &source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::VersionMismatch
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(
            fx.sink
                .published(read_spec.share, read_spec.destination)
                .is_none()
        );
    }

    #[test]
    fn destination_version_change_before_commit_blocks_write_publication() {
        let payload = b"sixteen-byte-msg";
        let mut fx = StagedFixture::write("dev-a", payload);
        let spec = fx.spec;

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(payload),
                &mut fx.sink,
            )
            .unwrap();

        // Destination file changed concurrently before commit.
        fx.sink
            .register_destination(spec.share, spec.destination, FileVersion::new(99).unwrap());
        assert_eq!(
            fx.engine
                .commit_write(
                    &mut fx.coord,
                    &fx.att,
                    commit_req(h.id, r1.next_token, spec),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::VersionMismatch
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn same_length_staging_corruption_never_reaches_a_destination() {
        let content = b"sealed bytes";
        let mut fx = StagedFixture::write("a", content);
        let spec = fx.spec;
        let handle = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let sent = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(handle.id, handle.token, 0, content.len()),
                &mut Cursor::new(content),
                &mut fx.sink,
            )
            .unwrap();
        fx.sink.staged.get_mut(&handle.id).unwrap()[0] ^= 1;
        assert_eq!(
            fx.engine.commit_write(
                &mut fx.coord,
                &fx.att,
                commit_req(handle.id, sent.next_token, spec),
                &mut fx.sink
            ),
            Err(TransferError::IntegrityMismatch)
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn sha256_mismatch_blocks_final_commit_and_discards_staging() {
        let expected = b"expected-content";
        let corrupted = b"corrupted-conten";
        assert_eq!(expected.len(), corrupted.len());
        let mut fx = StagedFixture::write("dev-a", expected);
        let spec = fx.spec;

        let h = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        let r1 = fx
            .engine
            .write_chunk(
                &mut fx.coord,
                &fx.att,
                chunk_req(h.id, h.token, 0, 16),
                &mut Cursor::new(corrupted),
                &mut fx.sink,
            )
            .unwrap();
        assert_eq!(
            fx.engine
                .commit_write(
                    &mut fx.coord,
                    &fx.att,
                    commit_req(h.id, r1.next_token, spec),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::IntegrityMismatch
        );
        assert_eq!(fx.sink.staged_count(), 0);
        assert_eq!(fx.engine.active_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());
    }

    #[test]
    fn interrupted_writes_and_incomplete_commits_never_publish_partial_destinations() {
        let payload = b"0123456789abcdef0123456789abcdef";
        let mut fx = StagedFixture::write("dev-a", payload);
        let spec = fx.spec;

        // 1) Short/interrupted caller reader does not advance offset and blocks premature commit.
        let h1 = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h1.id, h1.token, 0, 16),
                    &mut Cursor::new(&payload[..7]),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InterruptedWrite
        );
        assert_eq!(fx.engine.snapshot(h1.id).unwrap().offset, 0);
        assert_eq!(
            fx.engine
                .commit_write(
                    &mut fx.coord,
                    &fx.att,
                    commit_req(h1.id, h1.token, spec),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::IncompleteTransfer
        );
        assert!(fx.sink.published(spec.share, spec.destination).is_none());

        // 2) Partial/interrupted staging sink write immediately aborts staging and retires transfer.
        fx.sink.next_write_fault = Some(WriteFault::InterruptAfter(5));
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h1.id, h1.token, 0, 16),
                    &mut Cursor::new(&payload[..16]),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InterruptedWrite
        );
        assert_eq!(fx.engine.active_count(), 0);
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());

        // 3) WriteZero fault also aborts staging and avoids partial final destination.
        let h2 = fx
            .engine
            .begin_write(&mut fx.coord, &fx.att, spec, &mut fx.sink)
            .unwrap();
        fx.sink.next_write_fault = Some(WriteFault::WriteZero);
        assert_eq!(
            fx.engine
                .write_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h2.id, h2.token, 0, 16),
                    &mut Cursor::new(&payload[..16]),
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InterruptedWrite
        );
        assert_eq!(fx.engine.active_count(), 0);
        assert_eq!(fx.sink.staged_count(), 0);
        assert!(fx.sink.published(spec.share, spec.destination).is_none());

        // 4) Interrupted workspace source read fails without advancing offset or publishing.
        let read_spec = spec_for(TransferDirection::ReadFromWorkspace, payload);
        let mut source = MemorySource::new();
        source.insert(
            read_spec.share,
            read_spec.source,
            read_spec.file_version,
            payload.to_vec(),
        );
        source.interrupt_next_read_after = Some(6);
        let h3 = fx
            .engine
            .begin_read(&mut fx.coord, &fx.att, read_spec, &source, &mut fx.sink)
            .unwrap();
        assert_eq!(
            fx.engine
                .read_chunk(
                    &mut fx.coord,
                    &fx.att,
                    chunk_req(h3.id, h3.token, 0, 16),
                    &mut source,
                    &mut fx.sink,
                )
                .unwrap_err(),
            TransferError::InterruptedRead
        );
        assert_eq!(fx.engine.snapshot(h3.id).unwrap().offset, 0);
        assert!(
            fx.sink
                .published(read_spec.share, read_spec.destination)
                .is_none()
        );
    }

    #[test]
    fn zero_identities_destination_busy_and_limits_are_enforced() {
        assert_eq!(ShareId::new(0).unwrap_err(), TransferError::InvalidIdentity);
        assert_eq!(
            SourceId::new(0).unwrap_err(),
            TransferError::InvalidIdentity
        );
        assert_eq!(
            DestinationId::new(0).unwrap_err(),
            TransferError::InvalidIdentity
        );
        assert_eq!(
            FileVersion::new(0).unwrap_err(),
            TransferError::InvalidIdentity
        );
        assert_eq!(
            TransferEngine::new(TransferLimits {
                max_chunk_bytes: 0,
                ..TransferLimits::default()
            })
            .err(),
            Some(TransferError::InvalidLimits)
        );
        assert_eq!(
            TransferEngine::new(TransferLimits {
                max_chunk_bytes: MAX_CHUNK_BYTES_CAP + 1,
                ..TransferLimits::default()
            })
            .err(),
            Some(TransferError::InvalidLimits)
        );

        let pres = presentation();
        let (mut coord, att) = start_coordinator("dev-a", pres, full_file_grant(pres));
        let payload = b"bounded";
        let spec1 = spec_for(TransferDirection::WriteToWorkspace, payload);
        let spec2 = TransferSpec {
            destination: DestinationId::new(31).unwrap(),
            ..spec1
        };

        let mut sink = MemorySink::new();
        sink.register_destination(spec1.share, spec1.destination, spec1.file_version);
        sink.register_destination(spec2.share, spec2.destination, spec2.file_version);

        let mut engine = TransferEngine::new(TransferLimits {
            max_chunk_bytes: 16,
            max_transfer_bytes: 64,
            max_active_transfers: 1,
        })
        .unwrap();

        let _h1 = engine
            .begin_write(&mut coord, &att, spec1, &mut sink)
            .unwrap();
        // Second transfer exceeds max_active_transfers.
        assert_eq!(
            engine
                .begin_write(&mut coord, &att, spec2, &mut sink)
                .unwrap_err(),
            TransferError::TooManyTransfers
        );

        let mut engine2 = TransferEngine::new(TransferLimits {
            max_chunk_bytes: 16,
            max_transfer_bytes: 64,
            max_active_transfers: 2,
        })
        .unwrap();
        let _h2 = engine2
            .begin_write(&mut coord, &att, spec1, &mut sink)
            .unwrap();
        // Same destination cannot have two concurrent transfers.
        assert_eq!(
            engine2
                .begin_write(&mut coord, &att, spec1, &mut sink)
                .unwrap_err(),
            TransferError::DestinationBusy
        );
        // Oversized transfer rejected at begin.
        let oversized = TransferSpec {
            destination: DestinationId::new(31).unwrap(),
            total_size: 65,
            ..spec1
        };
        assert_eq!(
            engine2
                .begin_write(&mut coord, &att, oversized, &mut sink)
                .unwrap_err(),
            TransferError::SizeExceeded
        );
    }

    #[test]
    fn direct_shared_folder_download_upload_resume_and_commit() {
        use rubylight_wire::work_files::{
            Direction as WireDirection, File as WireFile, MAX_CHUNK, Record as WireRecord,
            Request as WireRequest,
        };
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!(
            "rubylight-direct-transfer-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let pres = presentation();
        let mut grant = full_file_grant(pres);
        grant.clipboard_read = true;
        grant.clipboard_write = true;
        let (mut coord, att) = start_coordinator("dev-a", pres, grant.clone());

        let open_private_slot =
            |name: &str, share: ShareId, dest: DestinationId, ver: FileVersion| {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(dir.join(name))
                    .unwrap();
                storage::PrivateSlot::new(file, share, dest, ver).unwrap()
            };
        let open_pinned = |name: &str, share: ShareId, source: SourceId, ver: FileVersion| {
            storage::PinnedSource::new(
                std::fs::File::open(dir.join(name)).unwrap(),
                share,
                source,
                ver,
            )
            .unwrap()
        };

        let share = ShareId::new(10).unwrap();
        let ul_share = ShareId::new(11).unwrap();
        let ro_share = ShareId::new(12).unwrap();
        let provisioning = crate::workstation::setup::WorkstationProvisioning {
            enabled: true,
            port: crate::workstation::setup::DEFAULT_WORK_PORT,
            shared_folders: vec![
                crate::workstation::setup::SharedFolderConfig {
                    id: share.get(),
                    name: "Downloads".into(),
                    path: std::path::PathBuf::from(r"C:\Work\Downloads"),
                    read_only: true,
                },
                crate::workstation::setup::SharedFolderConfig {
                    id: ul_share.get(),
                    name: "Uploads".into(),
                    path: std::path::PathBuf::from(r"C:\Work\Uploads"),
                    read_only: false,
                },
                crate::workstation::setup::SharedFolderConfig {
                    id: ro_share.get(),
                    name: "ReadOnlyArchive".into(),
                    path: std::path::PathBuf::from(r"C:\Work\Archive"),
                    read_only: true,
                },
            ],
            ..Default::default()
        };
        coord.set_share_policy(1, provisioning.clone()).unwrap();

        // 1. Direct shared-folder download (host -> client) across 2 chunks with detach + resume.
        let dl_bytes: Vec<u8> = (0..(MAX_CHUNK + 137)).map(|i| (i % 251) as u8).collect();
        let dl_path = dir.join("shared-source.bin");
        std::fs::write(&dl_path, &dl_bytes).unwrap();
        let source_id = SourceId::new(20).unwrap();
        let version = FileVersion::new(30).unwrap();
        let dest_id = DestinationId::new(40).unwrap();
        let pinned = open_pinned("shared-source.bin", share, source_id, version);
        assert_eq!(pinned.share(), share);
        assert_eq!(pinned.source(), source_id);
        assert_eq!(pinned.version(), version);
        assert_eq!(pinned.size(), dl_bytes.len() as u64);

        let direct_dl = service::DirectFile::from_pinned(&pinned);
        // Debug on DirectFile and ShareApproval never exposes raw digests or IDs.
        let dl_dbg = format!("{direct_dl:?}");
        assert!(!dl_dbg.contains("share"));
        assert!(!dl_dbg.contains("sha256"));
        let dl_approval = coord
            .approve_share_transfer(share, dest_id, WireDirection::Download)
            .unwrap();
        assert!(!format!("{dl_approval:?}").contains("destination"));
        let dl_wire = WireFile {
            direction: WireDirection::Download,
            share: share.get(),
            source: source_id.get(),
            version: version.get(),
            destination: dest_id.get(),
            size: dl_bytes.len() as u64,
            sha256: *direct_dl.sha256.as_bytes(),
        };
        let dl_req = WireRequest {
            challenge: [7u8; 16],
            file: dl_wire,
            offset: 0,
        };
        let (dl_link, dl_invite) = coord
            .begin_direct_file(
                &att,
                direct_dl,
                dl_approval,
                service::Target::Download {
                    source: pinned,
                    destination: dest_id,
                },
                dl_req,
            )
            .unwrap();
        assert_eq!(
            coord.file_transfer_direction(&att, dl_link),
            Some(WireDirection::Download)
        );
        // A direct share is independent of clipboard access both while
        // streaming and across the subsequent detach and resume.
        grant.clipboard_read = false;
        coord.grant("dev-a", grant.clone()).unwrap();
        // Viewers / stale attachments cannot inspect transfer direction or paused links.
        coord
            .grant(
                "viewer-b",
                Permissions {
                    viewer: Some(pres),
                    ..Default::default()
                },
            )
            .unwrap();
        let viewer_att = coord
            .admit(AttachRequest {
                device: DeviceSession::new("viewer-b", true, true),
                role: Role::Viewer,
                path: AccessPath::Lan,
                presentation: pres,
            })
            .unwrap();
        assert_eq!(coord.file_transfer_direction(&viewer_att, dl_link), None);
        assert!(coord.paused_file_links(&viewer_att).is_empty());

        let mut client_dl = dl_invite
            .accept(&att.workspace_token(), att.generation, dl_req)
            .unwrap();

        // First chunk
        let chunk1 = coord.download_file_chunk(&att, dl_link).unwrap();
        let WireRecord::Data { offset, bytes } = client_dl.open(&chunk1).unwrap() else {
            panic!("expected Data record");
        };
        assert_eq!(offset, 0);
        assert_eq!(bytes.len(), MAX_CHUNK);
        let mut received = bytes.to_vec();
        let ack1 = client_dl
            .seal(&WireRecord::Ack {
                offset: MAX_CHUNK as u64,
            })
            .unwrap();
        assert!(matches!(
            coord.receive_file(&att, dl_link, &ack1).unwrap(),
            service::Reply::Acknowledged
        ));

        // The adapter may retain the reserved destination across detach,
        // but only until this particular binding is replaced or retired.
        let first = coord.file_lifetime(dl_link).unwrap();
        coord.detach().unwrap();
        grant.clipboard_write = false;
        coord.grant("dev-a", grant).unwrap();
        assert!(first.retained());
        // While detached, stale `att` cannot enumerate paused links or inspect direction.
        assert!(coord.paused_file_links(&att).is_empty());
        assert_eq!(coord.file_transfer_direction(&att, dl_link), None);
        let att2 = coord
            .resume(AttachRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
            })
            .unwrap()
            .attachment;
        assert!(coord.paused_file_links(&att).is_empty());
        let paused = coord.paused_file_links(&att2);
        assert!(paused == vec![dl_link]);
        assert_eq!(
            coord.file_transfer_direction(&att2, dl_link),
            Some(WireDirection::Download)
        );

        let resume_req = WireRequest {
            challenge: [8u8; 16],
            file: dl_wire,
            offset: MAX_CHUNK as u64,
        };
        let (dl_link2, dl_invite2) = coord.resume_file(&att2, dl_link, resume_req).unwrap();
        assert!(!first.retained());
        assert!(coord.file_lifetime(dl_link).is_none());
        let second = coord.file_lifetime(dl_link2).unwrap();
        let mut client_dl2 = dl_invite2
            .accept(&att2.workspace_token(), att2.generation, resume_req)
            .unwrap();

        // Second (final) chunk + Ack + Finish + Commit
        let chunk2 = coord.download_file_chunk(&att2, dl_link2).unwrap();
        let WireRecord::Data { offset, bytes } = client_dl2.open(&chunk2).unwrap() else {
            panic!("expected second Data record");
        };
        assert_eq!(offset, MAX_CHUNK as u64);
        received.extend_from_slice(&bytes);
        assert_eq!(received, dl_bytes);
        let ack2 = client_dl2
            .seal(&WireRecord::Ack {
                offset: dl_bytes.len() as u64,
            })
            .unwrap();
        assert!(matches!(
            coord.receive_file(&att2, dl_link2, &ack2).unwrap(),
            service::Reply::Acknowledged
        ));
        let finish_dl = client_dl2
            .seal(&WireRecord::Finish {
                sha256: *direct_dl.sha256.as_bytes(),
            })
            .unwrap();
        let service::Reply::Committed { confirmation, file } =
            coord.receive_file(&att2, dl_link2, &finish_dl).unwrap()
        else {
            panic!("expected download commit");
        };
        assert!(!second.retained());
        assert!(file.is_none());
        let WireRecord::Commit { sha256 } =
            client_dl2.open(&confirmation.committed().unwrap()).unwrap()
        else {
            panic!("expected Commit record");
        };
        assert_eq!(sha256, *direct_dl.sha256.as_bytes());
        assert_eq!(coord.file_transfer_count(), 0);

        // 2. Direct shared-folder upload (client -> host) with private staging commit.
        let ul_bytes = b"workstation-8-direct-upload-payload";
        let ul_digest = Sha256Digest::of_slice(ul_bytes);
        let ul_dest = DestinationId::new(41).unwrap();
        let ul_ver = FileVersion::new(51).unwrap();
        let slot = open_private_slot("private-stage.tmp", ul_share, ul_dest, ul_ver);

        let direct_ul = service::DirectFile {
            share: ul_share,
            source: SourceId::new(88).unwrap(),
            version: ul_ver,
            size: ul_bytes.len() as u64,
            sha256: ul_digest,
        };
        let ul_approval = coord
            .approve_share_transfer(ul_share, ul_dest, WireDirection::Upload)
            .unwrap();
        let ul_wire = WireFile {
            direction: WireDirection::Upload,
            share: ul_share.get(),
            source: direct_ul.source.get(),
            version: ul_ver.get(),
            destination: ul_dest.get(),
            size: ul_bytes.len() as u64,
            sha256: *ul_digest.as_bytes(),
        };
        let ul_req = WireRequest {
            challenge: [9u8; 16],
            file: ul_wire,
            offset: 0,
        };
        // Mismatched destination share or version across shares is refused with Conflict.
        let mismatch_slot = open_private_slot("mismatch-stage.tmp", ul_share, ul_dest, ul_ver);
        assert_eq!(
            coord
                .begin_direct_file(
                    &att2,
                    service::DirectFile {
                        share: ro_share,
                        ..direct_ul
                    },
                    ul_approval,
                    service::Target::Upload {
                        staging: mismatch_slot,
                        share: ul_share,
                        destination: ul_dest,
                        version: ul_ver,
                    },
                    ul_req,
                )
                .err(),
            Some(service::Error::Conflict)
        );
        let mismatch_ver_slot =
            open_private_slot("mismatch-ver-stage.tmp", ul_share, ul_dest, ul_ver);
        assert_eq!(
            coord
                .begin_direct_file(
                    &att2,
                    service::DirectFile {
                        version: FileVersion::new(77).unwrap(),
                        ..direct_ul
                    },
                    ul_approval,
                    service::Target::Upload {
                        staging: mismatch_ver_slot,
                        share: ul_share,
                        destination: ul_dest,
                        version: ul_ver,
                    },
                    ul_req,
                )
                .err(),
            Some(service::Error::Conflict)
        );
        let (ul_link, ul_invite) = coord
            .begin_direct_file(
                &att2,
                direct_ul,
                ul_approval,
                service::Target::Upload {
                    staging: slot,
                    share: ul_share,
                    destination: ul_dest,
                    version: ul_ver,
                },
                ul_req,
            )
            .unwrap();
        let mut client_ul = ul_invite
            .accept(&att2.workspace_token(), att2.generation, ul_req)
            .unwrap();
        let data_rec = client_ul
            .seal(&WireRecord::Data {
                offset: 0,
                bytes: zeroize::Zeroizing::new(ul_bytes.to_vec()),
            })
            .unwrap();
        let service::Reply::Ack(ack_rec) = coord.receive_file(&att2, ul_link, &data_rec).unwrap()
        else {
            panic!("expected upload Ack");
        };
        assert!(matches!(
            client_ul.open(&ack_rec).unwrap(),
            WireRecord::Ack { offset } if offset == ul_bytes.len() as u64
        ));
        let finish_ul = client_ul
            .seal(&WireRecord::Finish {
                sha256: *ul_digest.as_bytes(),
            })
            .unwrap();
        let service::Reply::Committed { confirmation, file } =
            coord.receive_file(&att2, ul_link, &finish_ul).unwrap()
        else {
            panic!("expected upload Commit");
        };
        let mut committed = file.expect("committed upload handle");
        let mut read_back = Vec::new();
        committed.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, ul_bytes);
        assert!(matches!(
            client_ul.open(&confirmation.committed().unwrap()).unwrap(),
            WireRecord::Commit { sha256 } if sha256 == *ul_digest.as_bytes()
        ));

        // 3. Uploads into read-only shares are rejected by ShareApproval & begin_direct_file.
        assert_eq!(
            coord.approve_share_transfer(ro_share, ul_dest, WireDirection::Upload),
            Err(service::Error::Denied)
        );
        let ro_slot = open_private_slot("ro-stage.tmp", ro_share, ul_dest, ul_ver);
        let forged_ro_approval = service::ShareApproval {
            share: ro_share,
            destination: ul_dest,
            direction: WireDirection::Upload,
            policy_revision: 1,
        };
        assert_eq!(
            coord
                .begin_direct_file(
                    &att2,
                    direct_ul,
                    forged_ro_approval,
                    service::Target::Upload {
                        staging: ro_slot,
                        share: ro_share,
                        destination: ul_dest,
                        version: ul_ver,
                    },
                    ul_req,
                )
                .err(),
            Some(service::Error::Denied)
        );

        // 4. Policy revision change while paused/active invalidates and refuses resume & publication.
        let mut f_rev = std::fs::File::create(dir.join("rev-check.bin")).unwrap();
        f_rev.write_all(&dl_bytes).unwrap();
        drop(f_rev);
        let pinned_rev = open_pinned("rev-check.bin", share, source_id, version);
        let direct_rev = service::DirectFile::from_pinned(&pinned_rev);
        let rev_approval = coord
            .approve_share_transfer(share, dest_id, WireDirection::Download)
            .unwrap();
        let rev_req = WireRequest {
            challenge: [11u8; 16],
            file: dl_wire,
            offset: 0,
        };
        let (rev_link, _rev_invite) = coord
            .begin_direct_file(
                &att2,
                direct_rev,
                rev_approval,
                service::Target::Download {
                    source: pinned_rev,
                    destination: dest_id,
                },
                rev_req,
            )
            .unwrap();
        coord.detach().unwrap();
        // Bump share policy revision -> paused transfer is immediately invalidated.
        coord.set_share_policy(2, provisioning.clone()).unwrap();
        let att3 = coord
            .resume(AttachRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
            })
            .unwrap()
            .attachment;
        assert!(coord.paused_file_links(&att3).is_empty());
        assert_eq!(
            coord
                .resume_file(
                    &att3,
                    rev_link,
                    WireRequest {
                        challenge: [12u8; 16],
                        file: dl_wire,
                        offset: 0,
                    },
                )
                .err(),
            Some(service::Error::Stale)
        );

        // Stale policy_revision approval (1 != 2) is rejected at start.
        let pinned_stale = open_pinned("rev-check.bin", share, source_id, version);
        assert_eq!(
            coord
                .begin_direct_file(
                    &att3,
                    direct_rev,
                    rev_approval,
                    service::Target::Download {
                        source: pinned_stale,
                        destination: dest_id,
                    },
                    rev_req,
                )
                .err(),
            Some(service::Error::Stale)
        );

        // 4b. Clearing share policy preserves the monotonic revision floor so reinstalling
        // the same revision can never resurrect an outstanding approval.
        coord.clear_share_policy();
        assert_eq!(
            coord.set_share_policy(2, provisioning.clone()),
            Err(crate::workstation::setup::SetupError::InvalidPolicyRevision)
        );
        coord.set_share_policy(3, provisioning.clone()).unwrap();

        // 5. Grant revocation blocks direct downloads without files_read.
        let mut no_read = full_file_grant(pres);
        no_read.files_read = false;
        coord.grant("dev-a", no_read).unwrap();
        let mut f2 = std::fs::File::create(dir.join("denied.bin")).unwrap();
        f2.write_all(b"denied").unwrap();
        drop(f2);
        let pinned2 = open_pinned("denied.bin", share, source_id, version);
        let direct_denied = service::DirectFile::from_pinned(&pinned2);
        let denied_approval = coord
            .approve_share_transfer(share, dest_id, WireDirection::Download)
            .unwrap();
        let denied_req = WireRequest {
            challenge: [10u8; 16],
            file: WireFile {
                direction: WireDirection::Download,
                share: share.get(),
                source: source_id.get(),
                version: version.get(),
                destination: dest_id.get(),
                size: direct_denied.size,
                sha256: *direct_denied.sha256.as_bytes(),
            },
            offset: 0,
        };
        assert_eq!(
            coord
                .begin_direct_file(
                    &att3,
                    direct_denied,
                    denied_approval,
                    service::Target::Download {
                        source: pinned2,
                        destination: dest_id,
                    },
                    denied_req,
                )
                .err(),
            Some(service::Error::Denied)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
