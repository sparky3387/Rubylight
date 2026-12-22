//! Portable `std::fs::File` handle adapters for Workstation Mode file transfers.
//!
//! This module implements [`TransferSource`] ([`PinnedSource`]) and [`StagingSink`]
//! ([`PrivateSlot`]) strictly over caller-opened regular `std::fs::File` handles such as
//! anonymous tempfiles. It never accepts, parses, resolves, or opens OS paths or filenames,
//! performs no path publication, rename/move, backup, system change, or remote control, and
//! makes no claim of OS or filesystem isolation beyond portable handle checks.
//!
//! Trusted-caller contracts:
//!
//! * [`PinnedSource`] binds one already-opened regular file handle to `(ShareId, SourceId,
//!   FileVersion)` and pins its baseline length and modification timestamp. Every `stat`,
//!   `open_at`, and `Read::read` rechecks those invariants and fails closed without returning
//!   content if the handle's metadata or cursor changes. Portable handle metadata cannot by
//!   itself create an OS snapshot against external writers; whole-content SHA-256 verification
//!   in [`super::TransferEngine`] remains mandatory.
//! * [`PrivateSlot`] requires the trusted caller to supply a fresh, empty, exclusively owned
//!   private regular file handle with no external writers or shared path visibility (for
//!   example an anonymous unlinked handle). It stages at most one transfer, enforces exact
//!   bounds and offsets, streams a bounded-memory SHA-256 rehash and sync during both seal
//!   and commit, invalidates any changed size, timestamp, or content tamper between seal and
//!   publication, and exposes the verified handle positioned at offset zero only through
//!   [`PrivateSlot::take_committed`] after a matching `commit_staging`.

use super::{
    DestinationId, FileVersion, ObjectState, Sha256Digest, ShareId, SourceId, StagingSink,
    StorageError, TransferDirection, TransferId, TransferSource, TransferSpec,
};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    time::SystemTime,
};

/// Fixed stack buffer size for streaming SHA-256 verification (16 KiB, zero heap allocation).
const REHASH_BUFFER_BYTES: usize = 16 * 1024;

/// Maximum consecutive `ErrorKind::Interrupted` retries during a streaming rehash.
const MAX_INTERRUPTED_RETRIES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
}

fn map_io_error(err: io::Error) -> StorageError {
    if err.kind() == io::ErrorKind::Interrupted {
        StorageError::Interrupted
    } else {
        StorageError::Io(err.kind())
    }
}

fn storage_error_to_io(err: StorageError) -> io::Error {
    match err {
        StorageError::NotFound => io::Error::new(io::ErrorKind::NotFound, "object not found"),
        StorageError::ShareMismatch => {
            io::Error::new(io::ErrorKind::PermissionDenied, "share mismatch")
        }
        StorageError::VersionMismatch => {
            io::Error::new(io::ErrorKind::InvalidData, "file metadata changed")
        }
        StorageError::SizeMismatch => {
            io::Error::new(io::ErrorKind::InvalidData, "file size mismatch")
        }
        StorageError::OffsetMismatch => {
            io::Error::new(io::ErrorKind::InvalidInput, "file offset mismatch")
        }
        StorageError::Interrupted => {
            io::Error::new(io::ErrorKind::Interrupted, "storage operation interrupted")
        }
        StorageError::Io(kind) => io::Error::new(kind, "storage I/O failure"),
        StorageError::Failed(_) => io::Error::new(io::ErrorKind::InvalidData, "storage failure"),
    }
}

fn inspect_regular_file(file: &File) -> Result<FileStamp, StorageError> {
    let meta = file.metadata().map_err(map_io_error)?;
    if !meta.is_file() {
        return Err(StorageError::failed("handle is not a regular file"));
    }
    let modified = meta.modified().map_err(map_io_error)?;
    Ok(FileStamp {
        len: meta.len(),
        modified,
    })
}

fn verify_stamp(
    current: FileStamp,
    expected: FileStamp,
    expected_len: u64,
) -> Result<(), StorageError> {
    if current.len != expected_len || current.len != expected.len {
        return Err(StorageError::SizeMismatch);
    }
    if current.modified != expected.modified {
        return Err(StorageError::VersionMismatch);
    }
    Ok(())
}

fn stream_rehash(file: &mut File, expected_len: u64) -> Result<Sha256Digest, StorageError> {
    let landed = file.seek(SeekFrom::Start(0)).map_err(map_io_error)?;
    if landed != 0 {
        return Err(StorageError::OffsetMismatch);
    }

    let mut hasher = Sha256::new();
    let mut buf = zeroize::Zeroizing::new([0u8; REHASH_BUFFER_BYTES]);
    let mut hashed: u64 = 0;
    let mut interrupted_retries: usize = 0;

    let result = loop {
        match file.read(&mut buf[..]) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                interrupted_retries = 0;
                let Some(next) = hashed.checked_add(n as u64) else {
                    break Err(StorageError::SizeMismatch);
                };
                if next > expected_len {
                    break Err(StorageError::SizeMismatch);
                }
                hasher.update(&buf[..n]);
                hashed = next;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                interrupted_retries += 1;
                if interrupted_retries > MAX_INTERRUPTED_RETRIES {
                    break Err(StorageError::Interrupted);
                }
            }
            Err(err) => break Err(map_io_error(err)),
        }
    };

    buf.fill(0);
    result?;

    if hashed != expected_len {
        return Err(StorageError::SizeMismatch);
    }

    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(Sha256Digest::new(out))
}

/// Pinned `std::fs::File` adapter implementing [`TransferSource`] without OS paths.
///
/// The caller provides an already-opened regular file handle. Baseline length and
/// modification time are recorded on construction and rechecked on `stat`, `open_at`, and
/// before and after every `Read::read`. Any observed metadata or cursor drift latches the
/// source invalid and suppresses returned bytes.
pub struct PinnedSource {
    file: File,
    share: ShareId,
    source: SourceId,
    version: FileVersion,
    baseline: FileStamp,
    digest: Sha256Digest,
    invalidated: bool,
}

impl fmt::Debug for PinnedSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedSource")
            .field("share", &self.share)
            .field("source", &self.source)
            .field("version", &self.version)
            .field("size", &self.baseline.len)
            .field("invalidated", &self.invalidated)
            .finish()
    }
}

impl PinnedSource {
    /// Pin an already-opened regular file handle to explicit opaque transfer identities.
    pub fn new(
        mut file: File,
        share: ShareId,
        source: SourceId,
        version: FileVersion,
    ) -> Result<Self, StorageError> {
        let baseline = inspect_regular_file(&file)?;
        // Pin before admitting the object, outside the live coordinator.
        // An equally long but different selection must never go on the wire.
        if baseline.len > super::DEFAULT_MAX_TRANSFER_BYTES {
            return Err(StorageError::SizeMismatch);
        }
        let digest = stream_rehash(&mut file, baseline.len)?;
        let landed = file.seek(SeekFrom::Start(0)).map_err(map_io_error)?;
        if landed != 0 {
            return Err(StorageError::OffsetMismatch);
        }
        let post = inspect_regular_file(&file)?;
        verify_stamp(post, baseline, baseline.len)?;
        Ok(Self {
            file,
            share,
            source,
            version,
            baseline,
            digest,
            invalidated: false,
        })
    }

    /// Digest for the original offer. The handle must stay private and
    /// immutable throughout its lifetime, including clean disconnects.
    pub fn digest(&self) -> Sha256Digest {
        self.digest
    }

    /// Opaque share identifier bound to this pinned source.
    pub fn share(&self) -> ShareId {
        self.share
    }

    /// Opaque source object identifier bound to this pinned source.
    pub fn source(&self) -> SourceId {
        self.source
    }

    /// Opaque file version bound to this pinned source.
    pub fn version(&self) -> FileVersion {
        self.version
    }

    /// Baseline byte length verified when this source was pinned.
    pub fn size(&self) -> u64 {
        self.baseline.len
    }

    fn verify_baseline(&self) -> Result<(), StorageError> {
        if self.invalidated {
            return Err(StorageError::VersionMismatch);
        }
        let current = inspect_regular_file(&self.file)?;
        verify_stamp(current, self.baseline, self.baseline.len)
    }

    fn recheck_baseline_mut(&mut self) -> Result<(), StorageError> {
        match self.verify_baseline() {
            Ok(()) => Ok(()),
            Err(err) => {
                self.invalidated = true;
                Err(err)
            }
        }
    }
}

/// Bounded reader borrowed from [`PinnedSource`] positioned at an exact offset.
pub struct PinnedSourceReader<'a> {
    source: &'a mut PinnedSource,
    position: u64,
}

impl fmt::Debug for PinnedSourceReader<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedSourceReader")
            .field("share", &self.source.share)
            .field("source", &self.source.source)
            .field("position", &self.position)
            .field("size", &self.source.baseline.len)
            .finish()
    }
}

impl Read for PinnedSourceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Err(err) = self.source.recheck_baseline_mut() {
            return Err(storage_error_to_io(err));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(remaining) = self.source.baseline.len.checked_sub(self.position) else {
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned source offset out of bounds",
            ));
        };
        if remaining == 0 {
            return Ok(0);
        }
        let pre_pos = match self.source.file.stream_position() {
            Ok(pos) => pos,
            Err(err) => {
                self.source.invalidated = true;
                return Err(err);
            }
        };
        if pre_pos != self.position {
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned source cursor changed",
            ));
        }

        let max_read = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let read_len = match self.source.file.read(&mut buf[..max_read]) {
            Ok(n) => n,
            Err(err) => {
                if err.kind() != io::ErrorKind::Interrupted {
                    self.source.invalidated = true;
                }
                return Err(err);
            }
        };
        if read_len > max_read {
            buf[..max_read].fill(0);
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned source read exceeded bounds",
            ));
        }
        if read_len == 0 {
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "pinned source ended before baseline length",
            ));
        }
        if let Err(err) = self.source.recheck_baseline_mut() {
            buf[..read_len].fill(0);
            return Err(storage_error_to_io(err));
        }
        let Some(new_pos) = self.position.checked_add(read_len as u64) else {
            buf[..read_len].fill(0);
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned source offset overflow",
            ));
        };
        if new_pos > self.source.baseline.len {
            buf[..read_len].fill(0);
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned source read exceeded baseline length",
            ));
        }
        let post_pos = match self.source.file.stream_position() {
            Ok(pos) => pos,
            Err(err) => {
                buf[..read_len].fill(0);
                self.source.invalidated = true;
                return Err(err);
            }
        };
        if post_pos != new_pos {
            buf[..read_len].fill(0);
            self.source.invalidated = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pinned source cursor drifted after read",
            ));
        }

        self.position = new_pos;
        Ok(read_len)
    }
}

impl TransferSource for PinnedSource {
    type Reader<'a> = PinnedSourceReader<'a>;

    fn stat(&self, share: ShareId, source: SourceId) -> Result<ObjectState, StorageError> {
        if share != self.share {
            return Err(StorageError::ShareMismatch);
        }
        if source != self.source {
            return Err(StorageError::NotFound);
        }
        self.verify_baseline()?;
        Ok(ObjectState {
            share: self.share,
            file_version: self.version,
            size: self.baseline.len,
        })
    }

    fn open_at(
        &mut self,
        share: ShareId,
        source: SourceId,
        expected_version: FileVersion,
        offset: u64,
    ) -> Result<Self::Reader<'_>, StorageError> {
        if share != self.share {
            return Err(StorageError::ShareMismatch);
        }
        if source != self.source {
            return Err(StorageError::NotFound);
        }
        if expected_version != self.version {
            return Err(StorageError::VersionMismatch);
        }
        self.recheck_baseline_mut()?;
        if offset > self.baseline.len {
            return Err(StorageError::OffsetMismatch);
        }
        let landed = self.file.seek(SeekFrom::Start(offset)).map_err(|err| {
            self.invalidated = true;
            map_io_error(err)
        })?;
        if landed != offset {
            self.invalidated = true;
            return Err(StorageError::OffsetMismatch);
        }
        self.recheck_baseline_mut()?;
        Ok(PinnedSourceReader {
            source: self,
            position: offset,
        })
    }
}

enum SlotState {
    Ready {
        file: File,
        last_stamp: FileStamp,
    },
    Staging {
        file: File,
        transfer_id: TransferId,
        spec: TransferSpec,
        written: u64,
        last_stamp: FileStamp,
    },
    Sealed {
        file: File,
        transfer_id: TransferId,
        spec: TransferSpec,
        sealed_digest: Sha256Digest,
        sealed_stamp: FileStamp,
    },
    Committed {
        file: Option<File>,
        committed_stamp: FileStamp,
    },
    Aborted,
}

/// Single-transfer private staging slot implementing [`StagingSink`] over one `std::fs::File`.
///
/// Trusted-caller contract: the caller must supply a fresh, empty, exclusively owned private
/// regular staging file handle with no external writers (for example an anonymous unlinked
/// tempfile). This adapter does not publish to OS paths, perform renames/moves/backups, or
/// enforce OS-level filesystem isolation; after a verified `commit_staging`, the owning app
/// takes the verified handle positioned at byte zero via [`PrivateSlot::take_committed`].
pub struct PrivateSlot {
    share: ShareId,
    destination: DestinationId,
    expected_version: FileVersion,
    state: SlotState,
}

impl fmt::Debug for PrivateSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match &self.state {
            SlotState::Ready { .. } => "ready",
            SlotState::Staging { .. } => "staging",
            SlotState::Sealed { .. } => "sealed",
            SlotState::Committed { file, .. } => {
                if file.is_some() {
                    "committed"
                } else {
                    "taken"
                }
            }
            SlotState::Aborted => "aborted",
        };
        f.debug_struct("PrivateSlot")
            .field("share", &self.share)
            .field("destination", &self.destination)
            .field("expected_version", &self.expected_version)
            .field("state", &state)
            .finish()
    }
}

impl Drop for PrivateSlot {
    fn drop(&mut self) {
        match &self.state {
            SlotState::Staging { file, .. } | SlotState::Sealed { file, .. } => {
                let _ = file.set_len(0);
            }
            SlotState::Ready { .. } | SlotState::Committed { .. } | SlotState::Aborted => {}
        }
    }
}

impl PrivateSlot {
    /// Wrap a fresh, empty, exclusively owned private regular staging file for one transfer.
    ///
    /// Rejects non-regular, read-only, non-empty, non-zero-cursor, or non-read/write handles
    /// without mutating existing file contents.
    pub fn new(
        mut staging: File,
        share: ShareId,
        destination: DestinationId,
        version: FileVersion,
    ) -> Result<Self, StorageError> {
        let meta = staging.metadata().map_err(map_io_error)?;
        if !meta.is_file() {
            return Err(StorageError::failed("staging handle is not a regular file"));
        }
        if meta.permissions().readonly() {
            return Err(StorageError::failed("staging handle is read-only"));
        }
        if meta.len() != 0 {
            return Err(StorageError::SizeMismatch);
        }
        let pos = staging.stream_position().map_err(map_io_error)?;
        if pos != 0 {
            return Err(StorageError::OffsetMismatch);
        }
        // Verify read/write access on the empty handle without mutating contents.
        staging.write(&[]).map_err(map_io_error)?;
        let mut probe = [0u8; 1];
        match staging.read(&mut probe) {
            Ok(0) => {}
            Ok(_) => return Err(StorageError::SizeMismatch),
            Err(err) => return Err(map_io_error(err)),
        }
        let post_pos = staging.stream_position().map_err(map_io_error)?;
        if post_pos != 0 {
            return Err(StorageError::OffsetMismatch);
        }
        let last_stamp = inspect_regular_file(&staging)?;
        if last_stamp.len != 0 {
            return Err(StorageError::SizeMismatch);
        }
        Ok(Self {
            share,
            destination,
            expected_version: version,
            state: SlotState::Ready {
                file: staging,
                last_stamp,
            },
        })
    }

    /// Transfer the verified committed file handle positioned at offset zero to the owning app.
    ///
    /// Returns `None` before a matching `commit_staging` succeeds, after abort or tampering,
    /// or after the handle has already been taken once.
    pub fn take_committed(&mut self) -> Option<File> {
        let SlotState::Committed {
            file,
            committed_stamp,
        } = &mut self.state
        else {
            return None;
        };
        let mut handle = file.take()?;
        let current = inspect_regular_file(&handle).ok()?;
        if verify_stamp(current, *committed_stamp, committed_stamp.len).is_err() {
            return None;
        }
        if handle.seek(SeekFrom::Start(0)).ok()? != 0 {
            return None;
        }
        let post = inspect_regular_file(&handle).ok()?;
        if verify_stamp(post, *committed_stamp, committed_stamp.len).is_err() {
            return None;
        }
        Some(handle)
    }

    fn fail_closed(&mut self) {
        let prev = std::mem::replace(&mut self.state, SlotState::Aborted);
        match prev {
            SlotState::Ready { file, .. } => {
                drop(file);
            }
            SlotState::Staging { file, .. } | SlotState::Sealed { file, .. } => {
                let _ = file.set_len(0);
                drop(file);
            }
            SlotState::Committed { file, .. } => {
                drop(file);
            }
            SlotState::Aborted => {}
        }
    }
}

/// Bounded writer borrowed from [`PrivateSlot`] positioned at the exact staged offset.
pub struct PrivateSlotWriter<'a> {
    slot: &'a mut PrivateSlot,
    transfer_id: TransferId,
}

impl fmt::Debug for PrivateSlotWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivateSlotWriter")
            .field("transfer_id", &self.transfer_id)
            .finish()
    }
}

impl Write for PrivateSlotWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let outcome: io::Result<usize> = match &mut self.slot.state {
            SlotState::Staging {
                file,
                transfer_id,
                spec,
                written,
                last_stamp,
            } if *transfer_id == self.transfer_id => (|| {
                let pre_stamp = inspect_regular_file(file).map_err(storage_error_to_io)?;
                verify_stamp(pre_stamp, *last_stamp, *written).map_err(storage_error_to_io)?;
                let pos = file.stream_position()?;
                if pos != *written {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging cursor mismatch before write",
                    ));
                }
                let remaining = spec.total_size.checked_sub(*written).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging offset exceeded transfer size",
                    )
                })?;
                if buf.is_empty() {
                    return Ok(0);
                }
                let req_len = u64::try_from(buf.len()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "write size overflow")
                })?;
                if req_len > remaining {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "write exceeds declared transfer size",
                    ));
                }
                let n = file.write(buf)?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "staging write made no progress",
                    ));
                }
                if n > buf.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging write exceeded buffer length",
                    ));
                }
                let new_written = written.checked_add(n as u64).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "staging offset overflow")
                })?;
                if new_written > spec.total_size {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging write exceeded transfer size",
                    ));
                }
                let post_stamp = inspect_regular_file(file).map_err(storage_error_to_io)?;
                if post_stamp.len != new_written {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging length mismatch after write",
                    ));
                }
                let post_pos = file.stream_position()?;
                if post_pos != new_written {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging cursor mismatch after write",
                    ));
                }
                *written = new_written;
                *last_stamp = post_stamp;
                Ok(n)
            })(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "staging slot unavailable",
                ));
            }
        };

        match outcome {
            Ok(n) => Ok(n),
            Err(err) => {
                self.slot.fail_closed();
                Err(err)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let outcome: io::Result<()> = match &mut self.slot.state {
            SlotState::Staging {
                file,
                transfer_id,
                written,
                last_stamp,
                ..
            } if *transfer_id == self.transfer_id => (|| {
                file.flush()?;
                let stamp = inspect_regular_file(file).map_err(storage_error_to_io)?;
                verify_stamp(stamp, *last_stamp, *written).map_err(storage_error_to_io)?;
                let pos = file.stream_position()?;
                if pos != *written {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "staging cursor mismatch after flush",
                    ));
                }
                Ok(())
            })(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "staging slot unavailable",
                ));
            }
        };

        match outcome {
            Ok(()) => Ok(()),
            Err(err) => {
                self.slot.fail_closed();
                Err(err)
            }
        }
    }
}

impl StagingSink for PrivateSlot {
    type Writer<'a> = PrivateSlotWriter<'a>;

    fn verify_destination(
        &self,
        share: ShareId,
        destination: DestinationId,
        expected_version: FileVersion,
    ) -> Result<(), StorageError> {
        if share != self.share {
            return Err(StorageError::ShareMismatch);
        }
        if destination != self.destination {
            return Err(StorageError::NotFound);
        }
        if expected_version != self.expected_version {
            return Err(StorageError::VersionMismatch);
        }
        match &self.state {
            SlotState::Ready { file, last_stamp } => {
                let current = inspect_regular_file(file)?;
                verify_stamp(current, *last_stamp, 0)
            }
            SlotState::Staging {
                file,
                written,
                last_stamp,
                ..
            } => {
                let current = inspect_regular_file(file)?;
                verify_stamp(current, *last_stamp, *written)
            }
            SlotState::Sealed {
                file,
                spec,
                sealed_stamp,
                ..
            } => {
                let current = inspect_regular_file(file)?;
                verify_stamp(current, *sealed_stamp, spec.total_size)
            }
            SlotState::Committed { .. } => {
                Err(StorageError::failed("staging slot already committed"))
            }
            SlotState::Aborted => Err(StorageError::failed("staging slot aborted")),
        }
    }

    fn open_staging(
        &mut self,
        transfer_id: TransferId,
        spec: &TransferSpec,
    ) -> Result<(), StorageError> {
        // Both transfer directions are allowed so the same slot adapter can stage either
        // workstation-side or device-side destinations; the bound direction must still match
        // on commit.
        match spec.direction {
            TransferDirection::ReadFromWorkspace | TransferDirection::WriteToWorkspace => {}
        }
        if spec.share != self.share {
            return Err(StorageError::ShareMismatch);
        }
        if spec.destination != self.destination {
            return Err(StorageError::NotFound);
        }
        if spec.file_version != self.expected_version {
            return Err(StorageError::VersionMismatch);
        }
        match &self.state {
            SlotState::Ready { .. } => {}
            SlotState::Staging { .. } | SlotState::Sealed { .. } => {
                return Err(StorageError::failed("staging slot already in use"));
            }
            SlotState::Committed { .. } => {
                return Err(StorageError::failed("staging slot already committed"));
            }
            SlotState::Aborted => {
                return Err(StorageError::failed("staging slot aborted"));
            }
        }

        let SlotState::Ready {
            mut file,
            last_stamp,
        } = std::mem::replace(&mut self.state, SlotState::Aborted)
        else {
            return Err(StorageError::failed("staging slot unavailable"));
        };

        let check = (|| -> Result<(), StorageError> {
            let current = inspect_regular_file(&file)?;
            verify_stamp(current, last_stamp, 0)?;
            let pos = file.stream_position().map_err(map_io_error)?;
            if pos != 0 {
                return Err(StorageError::OffsetMismatch);
            }
            Ok(())
        })();

        match check {
            Ok(()) => {
                self.state = SlotState::Staging {
                    file,
                    transfer_id,
                    spec: *spec,
                    written: 0,
                    last_stamp,
                };
                Ok(())
            }
            Err(err) => {
                drop(file);
                Err(err)
            }
        }
    }

    fn staged_len(&self, transfer_id: TransferId) -> Result<u64, StorageError> {
        match &self.state {
            SlotState::Staging {
                file,
                transfer_id: active_id,
                written,
                last_stamp,
                ..
            } => {
                if transfer_id != *active_id {
                    return Err(StorageError::NotFound);
                }
                let current = inspect_regular_file(file)?;
                verify_stamp(current, *last_stamp, *written)?;
                Ok(*written)
            }
            SlotState::Sealed {
                file,
                transfer_id: active_id,
                spec,
                sealed_stamp,
                ..
            } => {
                if transfer_id != *active_id {
                    return Err(StorageError::NotFound);
                }
                let current = inspect_regular_file(file)?;
                verify_stamp(current, *sealed_stamp, spec.total_size)?;
                Ok(spec.total_size)
            }
            SlotState::Ready { .. } | SlotState::Committed { .. } | SlotState::Aborted => {
                Err(StorageError::NotFound)
            }
        }
    }

    fn seal_and_hash(&mut self, transfer_id: TransferId) -> Result<Sha256Digest, StorageError> {
        match &self.state {
            SlotState::Staging {
                transfer_id: active_id,
                ..
            } => {
                if *active_id != transfer_id {
                    return Err(StorageError::NotFound);
                }
            }
            SlotState::Sealed {
                transfer_id: active_id,
                ..
            } => {
                if *active_id != transfer_id {
                    return Err(StorageError::NotFound);
                }
                self.fail_closed();
                return Err(StorageError::failed("staging slot already sealed"));
            }
            SlotState::Ready { .. } | SlotState::Committed { .. } | SlotState::Aborted => {
                return Err(StorageError::NotFound);
            }
        }

        let SlotState::Staging {
            mut file,
            transfer_id: active_id,
            spec,
            written,
            last_stamp,
        } = std::mem::replace(&mut self.state, SlotState::Aborted)
        else {
            return Err(StorageError::NotFound);
        };

        let result = (|| -> Result<(Sha256Digest, FileStamp), StorageError> {
            let pre_sync = inspect_regular_file(&file)?;
            verify_stamp(pre_sync, last_stamp, written)?;
            if written != spec.total_size {
                return Err(StorageError::SizeMismatch);
            }
            file.sync_all().map_err(map_io_error)?;
            let post_sync = inspect_regular_file(&file)?;
            if post_sync.len != spec.total_size {
                return Err(StorageError::SizeMismatch);
            }
            let digest = stream_rehash(&mut file, spec.total_size)?;
            let after_hash = inspect_regular_file(&file)?;
            verify_stamp(after_hash, post_sync, spec.total_size)?;
            Ok((digest, after_hash))
        })();

        match result {
            Ok((sealed_digest, sealed_stamp)) => {
                self.state = SlotState::Sealed {
                    file,
                    transfer_id: active_id,
                    spec,
                    sealed_digest,
                    sealed_stamp,
                };
                Ok(sealed_digest)
            }
            Err(err) => {
                let _ = file.set_len(0);
                drop(file);
                Err(err)
            }
        }
    }

    fn open_staging_writer(
        &mut self,
        transfer_id: TransferId,
        expected_offset: u64,
    ) -> Result<Self::Writer<'_>, StorageError> {
        match &self.state {
            SlotState::Staging {
                transfer_id: active_id,
                ..
            } => {
                if *active_id != transfer_id {
                    return Err(StorageError::NotFound);
                }
            }
            SlotState::Sealed {
                transfer_id: active_id,
                ..
            } => {
                if *active_id != transfer_id {
                    return Err(StorageError::NotFound);
                }
                return Err(StorageError::failed("staging slot is sealed"));
            }
            SlotState::Committed { .. } => {
                return Err(StorageError::failed("staging slot already committed"));
            }
            SlotState::Aborted => {
                return Err(StorageError::failed("staging slot aborted"));
            }
            SlotState::Ready { .. } => {
                return Err(StorageError::NotFound);
            }
        }

        let check = match &mut self.state {
            SlotState::Staging {
                file,
                spec,
                written,
                last_stamp,
                ..
            } => {
                let current = inspect_regular_file(file);
                match current.and_then(|stamp| verify_stamp(stamp, *last_stamp, *written)) {
                    Err(err) => Err((err, true)),
                    Ok(()) => {
                        if expected_offset != *written {
                            Err((StorageError::OffsetMismatch, false))
                        } else if expected_offset > spec.total_size {
                            Err((StorageError::SizeMismatch, true))
                        } else {
                            match file.seek(SeekFrom::Start(expected_offset)) {
                                Ok(landed) if landed == expected_offset => Ok(()),
                                Ok(_) => Err((StorageError::OffsetMismatch, true)),
                                Err(err) => Err((map_io_error(err), true)),
                            }
                        }
                    }
                }
            }
            _ => Err((StorageError::NotFound, false)),
        };

        if let Err((err, abort)) = check {
            if abort {
                self.fail_closed();
            }
            return Err(err);
        }

        Ok(PrivateSlotWriter {
            slot: self,
            transfer_id,
        })
    }

    fn commit_staging(
        &mut self,
        transfer_id: TransferId,
        spec: &TransferSpec,
        verified_sha256: Sha256Digest,
    ) -> Result<FileVersion, StorageError> {
        match &self.state {
            SlotState::Sealed {
                transfer_id: active_id,
                ..
            } => {
                if *active_id != transfer_id {
                    return Err(StorageError::NotFound);
                }
            }
            SlotState::Staging {
                transfer_id: active_id,
                ..
            } => {
                if *active_id != transfer_id {
                    return Err(StorageError::NotFound);
                }
                self.fail_closed();
                return Err(StorageError::failed(
                    "staging slot must be sealed before commit",
                ));
            }
            SlotState::Committed { .. } => {
                return Err(StorageError::failed("staging slot already committed"));
            }
            SlotState::Aborted => {
                return Err(StorageError::failed("staging slot aborted"));
            }
            SlotState::Ready { .. } => {
                return Err(StorageError::NotFound);
            }
        }

        let SlotState::Sealed {
            mut file,
            spec: sealed_spec,
            sealed_digest,
            sealed_stamp,
            ..
        } = std::mem::replace(&mut self.state, SlotState::Aborted)
        else {
            return Err(StorageError::NotFound);
        };

        let result = (|| -> Result<(FileVersion, FileStamp), StorageError> {
            if spec.share != self.share || spec.share != sealed_spec.share {
                return Err(StorageError::ShareMismatch);
            }
            if spec.destination != self.destination || spec.destination != sealed_spec.destination {
                return Err(StorageError::NotFound);
            }
            if spec.file_version != self.expected_version
                || spec.file_version != sealed_spec.file_version
            {
                return Err(StorageError::VersionMismatch);
            }
            if spec.total_size != sealed_spec.total_size {
                return Err(StorageError::SizeMismatch);
            }
            if spec.direction != sealed_spec.direction {
                return Err(StorageError::failed("transfer direction mismatch"));
            }
            if spec.source != sealed_spec.source {
                return Err(StorageError::failed("transfer source mismatch"));
            }
            if spec.expected_sha256 != sealed_spec.expected_sha256 {
                return Err(StorageError::failed("transfer digest mismatch"));
            }
            if verified_sha256 != spec.expected_sha256 || verified_sha256 != sealed_digest {
                return Err(StorageError::failed("verified digest mismatch"));
            }

            let pre_sync = inspect_regular_file(&file)?;
            verify_stamp(pre_sync, sealed_stamp, sealed_spec.total_size)?;

            file.sync_all().map_err(map_io_error)?;
            let post_sync = inspect_regular_file(&file)?;
            verify_stamp(post_sync, sealed_stamp, sealed_spec.total_size)?;

            let rehashed = stream_rehash(&mut file, sealed_spec.total_size)?;
            if rehashed != verified_sha256 {
                return Err(StorageError::failed("staged content changed after seal"));
            }

            let landed = file.seek(SeekFrom::Start(0)).map_err(map_io_error)?;
            if landed != 0 {
                return Err(StorageError::OffsetMismatch);
            }

            let final_stamp = inspect_regular_file(&file)?;
            verify_stamp(final_stamp, sealed_stamp, sealed_spec.total_size)?;

            let next_raw = spec
                .file_version
                .get()
                .checked_add(1)
                .ok_or_else(|| StorageError::failed("file version overflow"))?;
            let next_version =
                FileVersion::new(next_raw).map_err(|_| StorageError::VersionMismatch)?;
            Ok((next_version, final_stamp))
        })();

        match result {
            Ok((committed_version, committed_stamp)) => {
                self.expected_version = committed_version;
                self.state = SlotState::Committed {
                    file: Some(file),
                    committed_stamp,
                };
                Ok(committed_version)
            }
            Err(err) => {
                let _ = file.set_len(0);
                drop(file);
                Err(err)
            }
        }
    }

    fn abort_staging(&mut self, transfer_id: TransferId) {
        let should_abort = match &self.state {
            SlotState::Staging {
                transfer_id: active_id,
                ..
            }
            | SlotState::Sealed {
                transfer_id: active_id,
                ..
            } => *active_id == transfer_id,
            SlotState::Ready { .. } | SlotState::Committed { .. } | SlotState::Aborted => false,
        };
        if should_abort {
            self.fail_closed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, Attachment, LockPolicy, Permissions, PresentationId, Role, SessionIdentity,
        provider::{AttachRequest, Coordinator, DeviceSession, StartRequest},
        test_provider::FakeProvider as TestProvider,
        transfer::{
            ChunkRequest, CommitRequest, ResumeRequest, TransferEngine, TransferError,
            TransferLimits,
        },
    };
    use std::{io::Cursor, time::Duration};
    use uuid::Uuid;

    fn share(raw: u64) -> ShareId {
        ShareId::new(raw).unwrap()
    }

    fn source_id(raw: u64) -> SourceId {
        SourceId::new(raw).unwrap()
    }

    fn dest_id(raw: u64) -> DestinationId {
        DestinationId::new(raw).unwrap()
    }

    fn version(raw: u64) -> FileVersion {
        FileVersion::new(raw).unwrap()
    }

    fn transfer_id() -> TransferId {
        TransferId(Uuid::new_v4())
    }

    fn spec_for(direction: TransferDirection, payload: &[u8]) -> TransferSpec {
        TransferSpec {
            direction,
            share: share(10),
            source: source_id(20),
            destination: dest_id(30),
            file_version: version(1),
            total_size: payload.len() as u64,
            expected_sha256: Sha256Digest::of_slice(payload),
        }
    }

    fn populated_tempfile(bytes: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        file
    }

    fn bump_modified(file: &File) {
        let orig = file.metadata().unwrap().modified().unwrap();
        let bumped = orig.checked_add(Duration::from_secs(10)).unwrap_or(orig);
        file.set_modified(bumped).unwrap();
    }

    fn start_coordinator() -> (Coordinator<TestProvider>, PresentationId, Attachment) {
        let pres = PresentationId::new();
        let mut coord = Coordinator::new(TestProvider::new().with_identity(SessionIdentity {
            provider: "storage-test-provider".into(),
            session_id: 2,
            account: "S-1-5-21-1000".into(),
            logon_id: 77,
            desktop: "WinSta0\\Default".into(),
            worker_pid: 4242,
            worker_created: 99,
        }));
        let live = coord
            .start(StartRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
                grant: Permissions {
                    viewer: Some(pres),
                    control: true,
                    files_read: true,
                    files_write: true,
                    ..Permissions::default()
                },
                lock_policy: LockPolicy::DisconnectOnLock,
            })
            .unwrap();
        (coord, pres, live.attachment)
    }

    #[test]
    fn pinned_source_reads_exact_offsets_and_handles_empty_file() {
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyz";
        // Cursor intentionally starts at EOF to confirm new() normalizes seek position.
        let file = populated_tempfile(payload);
        let mut source = PinnedSource::new(file, share(10), source_id(20), version(3)).unwrap();

        assert_eq!(
            source.stat(share(10), source_id(20)).unwrap(),
            ObjectState {
                share: share(10),
                file_version: version(3),
                size: payload.len() as u64,
            }
        );

        let mut mid = [0u8; 6];
        {
            let mut reader = source
                .open_at(share(10), source_id(20), version(3), 10)
                .unwrap();
            reader.read_exact(&mut mid).unwrap();
        }
        assert_eq!(&mid, b"abcdef");

        // Exact EOF open succeeds and yields 0 bytes.
        let mut eof_buf = [0xAAu8; 4];
        {
            let mut reader = source
                .open_at(share(10), source_id(20), version(3), payload.len() as u64)
                .unwrap();
            assert_eq!(reader.read(&mut eof_buf).unwrap(), 0);
        }
        assert_eq!(eof_buf, [0xAAu8; 4]);

        // Out-of-bounds offset fails without invalidating the source.
        assert_eq!(
            source
                .open_at(
                    share(10),
                    source_id(20),
                    version(3),
                    payload.len() as u64 + 1
                )
                .unwrap_err(),
            StorageError::OffsetMismatch
        );
        assert!(source.stat(share(10), source_id(20)).is_ok());

        // Empty 0-byte regular file is supported.
        let empty = tempfile::tempfile().unwrap();
        let mut empty_source =
            PinnedSource::new(empty, share(1), source_id(2), version(1)).unwrap();
        assert_eq!(empty_source.stat(share(1), source_id(2)).unwrap().size, 0);
        let mut reader = empty_source
            .open_at(share(1), source_id(2), version(1), 0)
            .unwrap();
        assert_eq!(reader.read(&mut eof_buf).unwrap(), 0);
    }

    #[test]
    fn pinned_source_rejects_unauthorized_ids_and_versions() {
        let file = populated_tempfile(b"authorized-source-data");
        let mut source = PinnedSource::new(file, share(10), source_id(20), version(5)).unwrap();

        assert_eq!(
            source.stat(share(99), source_id(20)).unwrap_err(),
            StorageError::ShareMismatch
        );
        assert_eq!(
            source.stat(share(10), source_id(99)).unwrap_err(),
            StorageError::NotFound
        );
        assert_eq!(
            source
                .open_at(share(99), source_id(20), version(5), 0)
                .unwrap_err(),
            StorageError::ShareMismatch
        );
        assert_eq!(
            source
                .open_at(share(10), source_id(99), version(5), 0)
                .unwrap_err(),
            StorageError::NotFound
        );
        assert_eq!(
            source
                .open_at(share(10), source_id(20), version(6), 0)
                .unwrap_err(),
            StorageError::VersionMismatch
        );
        // Rejected unauthorized probes do not invalidate legitimate reads.
        let mut buf = [0u8; 10];
        let mut reader = source
            .open_at(share(10), source_id(20), version(5), 0)
            .unwrap();
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"authorized");
    }

    #[test]
    fn pinned_source_rejects_metadata_or_cursor_change_without_returning_content() {
        // 1) Size growth between open_at and read.
        let file = populated_tempfile(b"original-bytes");
        let tamper = file.try_clone().unwrap();
        let mut source = PinnedSource::new(file, share(10), source_id(20), version(1)).unwrap();
        {
            let mut reader = source
                .open_at(share(10), source_id(20), version(1), 0)
                .unwrap();
            tamper.set_len(64).unwrap();
            let mut buf = [0xCCu8; 8];
            assert!(reader.read(&mut buf).is_err());
            assert_eq!(buf, [0xCCu8; 8]);
        }
        assert_eq!(
            source.stat(share(10), source_id(20)).unwrap_err(),
            StorageError::VersionMismatch
        );

        // 2) Size change detected directly on stat and open_at.
        let file = populated_tempfile(b"truncated-source");
        let tamper = file.try_clone().unwrap();
        let mut source = PinnedSource::new(file, share(10), source_id(20), version(1)).unwrap();
        tamper.set_len(4).unwrap();
        assert_eq!(
            source.stat(share(10), source_id(20)).unwrap_err(),
            StorageError::SizeMismatch
        );
        assert_eq!(
            source
                .open_at(share(10), source_id(20), version(1), 0)
                .unwrap_err(),
            StorageError::SizeMismatch
        );

        // 3) Timestamp change with unchanged length between open_at and read.
        let file = populated_tempfile(b"same-size-data");
        let tamper = file.try_clone().unwrap();
        let mut source = PinnedSource::new(file, share(10), source_id(20), version(1)).unwrap();
        {
            let mut reader = source
                .open_at(share(10), source_id(20), version(1), 0)
                .unwrap();
            bump_modified(&tamper);
            let mut buf = [0xDDu8; 8];
            assert!(reader.read(&mut buf).is_err());
            assert_eq!(buf, [0xDDu8; 8]);
        }
        assert_eq!(
            source.stat(share(10), source_id(20)).unwrap_err(),
            StorageError::VersionMismatch
        );

        // 4) External cursor shift between open_at and read.
        let file = populated_tempfile(b"cursor-checked-bytes");
        let mut tamper = file.try_clone().unwrap();
        let mut source = PinnedSource::new(file, share(10), source_id(20), version(1)).unwrap();
        {
            let mut reader = source
                .open_at(share(10), source_id(20), version(1), 0)
                .unwrap();
            tamper.seek(SeekFrom::Start(4)).unwrap();
            let mut buf = [0xEEu8; 8];
            assert!(reader.read(&mut buf).is_err());
            assert_eq!(buf, [0xEEu8; 8]);
        }
        assert_eq!(
            source.stat(share(10), source_id(20)).unwrap_err(),
            StorageError::VersionMismatch
        );
    }

    #[test]
    fn private_slot_rejects_non_empty_misaligned_and_readonly_handles() {
        // Non-empty file is rejected without truncating its existing contents.
        let non_empty = populated_tempfile(b"keep-me");
        let mut verify = non_empty.try_clone().unwrap();
        assert_eq!(
            PrivateSlot::new(non_empty, share(10), dest_id(30), version(1)).unwrap_err(),
            StorageError::SizeMismatch
        );
        verify.seek(SeekFrom::Start(0)).unwrap();
        let mut kept = Vec::new();
        verify.read_to_end(&mut kept).unwrap();
        assert_eq!(kept, b"keep-me");

        // Empty file with non-zero cursor is rejected as not fresh.
        let mut shifted = tempfile::tempfile().unwrap();
        shifted.seek(SeekFrom::Start(4)).unwrap();
        assert_eq!(
            PrivateSlot::new(shifted, share(10), dest_id(30), version(1)).unwrap_err(),
            StorageError::OffsetMismatch
        );

        // Read-only file is rejected; restore writable bit on cloned handle before drop.
        let ro = tempfile::tempfile().unwrap();
        let cleanup = ro.try_clone().unwrap();
        let original = ro.metadata().unwrap().permissions();
        let mut perms = original.clone();
        perms.set_readonly(true);
        ro.set_permissions(perms).unwrap();
        assert!(matches!(
            PrivateSlot::new(ro, share(10), dest_id(30), version(1)),
            Err(StorageError::Failed(_))
        ));
        cleanup.set_permissions(original).unwrap();
    }

    #[test]
    fn private_slot_enforces_bounds_exact_offsets_and_single_transfer_isolation() {
        let payload = b"0123456789abcdef";
        let spec = spec_for(TransferDirection::WriteToWorkspace, payload);
        let id = transfer_id();
        let wrong_id = transfer_id();

        let mut slot = PrivateSlot::new(
            tempfile::tempfile().unwrap(),
            share(10),
            dest_id(30),
            version(1),
        )
        .unwrap();
        assert!(slot.take_committed().is_none());

        // Unauthorized destination probes fail before open.
        assert_eq!(
            slot.verify_destination(share(99), dest_id(30), version(1))
                .unwrap_err(),
            StorageError::ShareMismatch
        );
        assert_eq!(
            slot.verify_destination(share(10), dest_id(99), version(1))
                .unwrap_err(),
            StorageError::NotFound
        );
        assert_eq!(
            slot.verify_destination(share(10), dest_id(30), version(2))
                .unwrap_err(),
            StorageError::VersionMismatch
        );

        slot.open_staging(id, &spec).unwrap();
        assert!(slot.take_committed().is_none());

        // Second transfer and wrong transfer IDs cannot disturb the active transfer.
        assert!(slot.open_staging(wrong_id, &spec).is_err());
        assert_eq!(
            slot.staged_len(wrong_id).unwrap_err(),
            StorageError::NotFound
        );
        assert_eq!(
            slot.open_staging_writer(wrong_id, 0).unwrap_err(),
            StorageError::NotFound
        );
        assert_eq!(
            slot.seal_and_hash(wrong_id).unwrap_err(),
            StorageError::NotFound
        );
        assert_eq!(
            slot.commit_staging(wrong_id, &spec, spec.expected_sha256)
                .unwrap_err(),
            StorageError::NotFound
        );
        slot.abort_staging(wrong_id);
        assert_eq!(slot.staged_len(id).unwrap(), 0);

        // Wrong offset is rejected without aborting active staging.
        assert_eq!(
            slot.open_staging_writer(id, 4).unwrap_err(),
            StorageError::OffsetMismatch
        );

        // Write first half cleanly.
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(&payload[..8]).unwrap();
            writer.flush().unwrap();
        }
        assert_eq!(slot.staged_len(id).unwrap(), 8);
        assert!(slot.take_committed().is_none());

        // Attempting to write past declared total_size fails closed and discards staging.
        {
            let mut writer = slot.open_staging_writer(id, 8).unwrap();
            let oversized = [b'x'; 9];
            assert!(writer.write(&oversized).is_err());
        }
        assert_eq!(slot.staged_len(id).unwrap_err(), StorageError::NotFound);
        assert!(slot.take_committed().is_none());
        assert!(
            slot.verify_destination(share(10), dest_id(30), version(1))
                .is_err()
        );
    }

    #[test]
    fn private_slot_commits_both_directions_with_streaming_rehash_and_handoff_at_zero() {
        // 1) ReadFromWorkspace with multi-buffer payload (> 32 KiB) to exercise streaming rehash.
        let large: Vec<u8> = (0..(REHASH_BUFFER_BYTES * 2 + 317))
            .map(|i| (i % 251) as u8)
            .collect();
        let read_spec = spec_for(TransferDirection::ReadFromWorkspace, &large);
        let id1 = transfer_id();
        let mut slot1 = PrivateSlot::new(
            tempfile::tempfile().unwrap(),
            share(10),
            dest_id(30),
            version(1),
        )
        .unwrap();
        slot1.open_staging(id1, &read_spec).unwrap();
        let mut offset = 0usize;
        while offset < large.len() {
            let end = (offset + 5000).min(large.len());
            let mut writer = slot1.open_staging_writer(id1, offset as u64).unwrap();
            writer.write_all(&large[offset..end]).unwrap();
            writer.flush().unwrap();
            offset = end;
        }
        let sealed = slot1.seal_and_hash(id1).unwrap();
        assert_eq!(sealed, read_spec.expected_sha256);
        // No access before commit_staging.
        assert!(slot1.take_committed().is_none());
        // Writes after seal are rejected.
        assert!(slot1.open_staging_writer(id1, large.len() as u64).is_err());

        let committed_ver = slot1.commit_staging(id1, &read_spec, sealed).unwrap();
        assert_eq!(committed_ver, version(2));
        // Idempotent abort after commit does not disturb committed output.
        slot1.abort_staging(id1);

        let mut committed_file = slot1.take_committed().unwrap();
        assert_eq!(committed_file.stream_position().unwrap(), 0);
        let mut read_back = Vec::new();
        committed_file.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, large);
        // Second take_committed returns None; slot cannot be reused.
        assert!(slot1.take_committed().is_none());
        assert!(slot1.open_staging(transfer_id(), &read_spec).is_err());

        // 2) WriteToWorkspace with empty 0-byte file.
        let empty_spec = spec_for(TransferDirection::WriteToWorkspace, &[]);
        let id2 = transfer_id();
        let mut slot2 = PrivateSlot::new(
            tempfile::tempfile().unwrap(),
            share(10),
            dest_id(30),
            version(1),
        )
        .unwrap();
        slot2.open_staging(id2, &empty_spec).unwrap();
        let empty_digest = slot2.seal_and_hash(id2).unwrap();
        assert_eq!(empty_digest, Sha256Digest::of_slice(&[]));
        assert_eq!(
            slot2
                .commit_staging(id2, &empty_spec, empty_digest)
                .unwrap(),
            version(2)
        );
        let mut empty_handle = slot2.take_committed().unwrap();
        assert_eq!(empty_handle.stream_position().unwrap(), 0);
        let mut buf = Vec::new();
        empty_handle.read_to_end(&mut buf).unwrap();
        assert!(buf.is_empty());
    }

    #[test]
    fn private_slot_rejects_unsealed_commit_and_spec_mismatches() {
        let payload = b"strict-spec-match";
        let spec = spec_for(TransferDirection::WriteToWorkspace, payload);

        // Commit before seal fails closed.
        let id = transfer_id();
        let mut slot = PrivateSlot::new(
            tempfile::tempfile().unwrap(),
            share(10),
            dest_id(30),
            version(1),
        )
        .unwrap();
        slot.open_staging(id, &spec).unwrap();
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(payload).unwrap();
        }
        assert!(
            slot.commit_staging(id, &spec, spec.expected_sha256)
                .is_err()
        );
        assert!(slot.take_committed().is_none());

        // Mismatched direction, share, source, version, or digest at commit all fail closed.
        let mismatches = [
            TransferSpec {
                direction: TransferDirection::ReadFromWorkspace,
                ..spec
            },
            TransferSpec {
                share: share(11),
                ..spec
            },
            TransferSpec {
                source: source_id(21),
                ..spec
            },
            TransferSpec {
                file_version: version(2),
                ..spec
            },
            TransferSpec {
                expected_sha256: Sha256Digest::of_slice(b"other-digest-data"),
                ..spec
            },
        ];
        for bad_spec in mismatches {
            let id = transfer_id();
            let mut slot = PrivateSlot::new(
                tempfile::tempfile().unwrap(),
                share(10),
                dest_id(30),
                version(1),
            )
            .unwrap();
            slot.open_staging(id, &spec).unwrap();
            {
                let mut writer = slot.open_staging_writer(id, 0).unwrap();
                writer.write_all(payload).unwrap();
            }
            let digest = slot.seal_and_hash(id).unwrap();
            assert!(slot.commit_staging(id, &bad_spec, digest).is_err());
            assert!(slot.take_committed().is_none());
        }
    }

    #[test]
    fn private_slot_invalidates_tamper_between_seal_and_commit_and_before_take() {
        let payload = b"seal-to-commit-integrity-check";
        let spec = spec_for(TransferDirection::WriteToWorkspace, payload);

        // 1) Same-size, same-timestamp content tamper between seal_and_hash and commit_staging.
        let file = tempfile::tempfile().unwrap();
        let mut tamper = file.try_clone().unwrap();
        let id = transfer_id();
        let mut slot = PrivateSlot::new(file, share(10), dest_id(30), version(1)).unwrap();
        slot.open_staging(id, &spec).unwrap();
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(payload).unwrap();
        }
        let digest = slot.seal_and_hash(id).unwrap();
        let orig_mtime = tamper.metadata().unwrap().modified().unwrap();
        tamper.seek(SeekFrom::Start(0)).unwrap();
        tamper.write_all(&[payload[0] ^ 0xFF]).unwrap();
        tamper.sync_all().unwrap();
        tamper.set_modified(orig_mtime).unwrap();
        assert!(slot.commit_staging(id, &spec, digest).is_err());
        assert!(slot.take_committed().is_none());

        // 2) Size change between seal_and_hash and commit_staging.
        let file = tempfile::tempfile().unwrap();
        let tamper = file.try_clone().unwrap();
        let id = transfer_id();
        let mut slot = PrivateSlot::new(file, share(10), dest_id(30), version(1)).unwrap();
        slot.open_staging(id, &spec).unwrap();
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(payload).unwrap();
        }
        let digest = slot.seal_and_hash(id).unwrap();
        tamper.set_len(payload.len() as u64 - 1).unwrap();
        assert_eq!(
            slot.commit_staging(id, &spec, digest).unwrap_err(),
            StorageError::SizeMismatch
        );
        assert!(slot.take_committed().is_none());

        // 3) Timestamp change with identical content between seal_and_hash and commit_staging.
        let file = tempfile::tempfile().unwrap();
        let tamper = file.try_clone().unwrap();
        let id = transfer_id();
        let mut slot = PrivateSlot::new(file, share(10), dest_id(30), version(1)).unwrap();
        slot.open_staging(id, &spec).unwrap();
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(payload).unwrap();
        }
        let digest = slot.seal_and_hash(id).unwrap();
        bump_modified(&tamper);
        assert_eq!(
            slot.commit_staging(id, &spec, digest).unwrap_err(),
            StorageError::VersionMismatch
        );
        assert!(slot.take_committed().is_none());

        // 4) Timestamp tamper after commit_staging prevents take_committed handoff.
        let file = tempfile::tempfile().unwrap();
        let tamper = file.try_clone().unwrap();
        let id = transfer_id();
        let mut slot = PrivateSlot::new(file, share(10), dest_id(30), version(1)).unwrap();
        slot.open_staging(id, &spec).unwrap();
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(payload).unwrap();
        }
        let digest = slot.seal_and_hash(id).unwrap();
        slot.commit_staging(id, &spec, digest).unwrap();
        bump_modified(&tamper);
        assert!(slot.take_committed().is_none());
    }

    #[test]
    fn private_slot_abort_is_idempotent_and_clears_partial_data() {
        let payload = b"partial-bytes-must-not-publish";
        let spec = spec_for(TransferDirection::WriteToWorkspace, payload);
        let file = tempfile::tempfile().unwrap();
        let probe = file.try_clone().unwrap();
        let id = transfer_id();
        let mut slot = PrivateSlot::new(file, share(10), dest_id(30), version(1)).unwrap();
        slot.open_staging(id, &spec).unwrap();
        {
            let mut writer = slot.open_staging_writer(id, 0).unwrap();
            writer.write_all(&payload[..10]).unwrap();
        }
        assert_eq!(slot.staged_len(id).unwrap(), 10);

        slot.abort_staging(id);
        slot.abort_staging(id);

        assert_eq!(probe.metadata().unwrap().len(), 0);
        assert_eq!(slot.staged_len(id).unwrap_err(), StorageError::NotFound);
        assert!(slot.take_committed().is_none());
        assert!(slot.open_staging(transfer_id(), &spec).is_err());
    }

    #[test]
    fn diagnostics_never_leak_raw_names_paths_or_contents() {
        let secret = b"SECRET_PAYLOAD_SENTINEL_DO_NOT_LOG";
        let spec = spec_for(TransferDirection::ReadFromWorkspace, secret);
        let src_file = populated_tempfile(secret);
        let mut source = PinnedSource::new(src_file, share(10), source_id(20), version(1)).unwrap();
        let mut slot = PrivateSlot::new(
            tempfile::tempfile().unwrap(),
            share(10),
            dest_id(30),
            version(1),
        )
        .unwrap();
        let id = transfer_id();
        slot.open_staging(id, &spec).unwrap();

        let src_dbg = format!("{source:?}");
        let reader_dbg = {
            let reader = source
                .open_at(share(10), source_id(20), version(1), 0)
                .unwrap();
            format!("{reader:?}")
        };
        let slot_dbg = format!("{slot:?}");
        let writer_dbg = {
            let writer = slot.open_staging_writer(id, 0).unwrap();
            format!("{writer:?}")
        };
        let err_dbg = format!("{:?}", slot.commit_staging(id, &spec, spec.expected_sha256));

        for diag in [src_dbg, reader_dbg, slot_dbg, writer_dbg, err_dbg] {
            assert!(!diag.contains("SECRET_PAYLOAD_SENTINEL"));
            assert!(!diag.contains("fd:"));
            assert!(!diag.contains("path:"));
            assert!(!diag.contains('/'));
            assert!(!diag.contains('\\'));
        }
    }

    #[test]
    fn transfer_engine_end_to_end_read_resume_commit_and_corruption_block() {
        let (mut coord, pres, att1) = start_coordinator();
        let payload = b"portable-file-handle-transfer-engine-roundtrip-payload";
        let read_spec = spec_for(TransferDirection::ReadFromWorkspace, payload);

        let mut source = PinnedSource::new(
            populated_tempfile(payload),
            share(10),
            source_id(20),
            version(1),
        )
        .unwrap();
        let mut sink = PrivateSlot::new(
            tempfile::tempfile().unwrap(),
            share(10),
            dest_id(30),
            version(1),
        )
        .unwrap();
        let mut engine = TransferEngine::new(TransferLimits {
            max_chunk_bytes: 16,
            max_transfer_bytes: 1024,
            max_active_transfers: 4,
        })
        .unwrap();

        let h = engine
            .begin_read(&mut coord, &att1, read_spec, &source, &mut sink)
            .unwrap();
        let r1 = engine
            .read_chunk(
                &mut coord,
                &att1,
                ChunkRequest {
                    id: h.id,
                    token: h.token,
                    offset: 0,
                    size: 16,
                },
                &mut source,
                &mut sink,
            )
            .unwrap();
        assert!(sink.take_committed().is_none());

        // Disconnect and resume on a fresh same-device attachment.
        coord.disconnect("dev-a").unwrap();
        let att2 = coord
            .resume(AttachRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
            })
            .unwrap()
            .attachment;
        let resumed = engine
            .resume_read(
                &mut coord,
                &att2,
                ResumeRequest {
                    id: h.id,
                    token: r1.next_token,
                    spec: read_spec,
                    expected_offset: 16,
                },
                &source,
                &mut sink,
            )
            .unwrap();

        let mut token = resumed.token;
        let mut offset = 16usize;
        while offset < payload.len() {
            let chunk_len = (payload.len() - offset).min(16);
            let r = engine
                .read_chunk(
                    &mut coord,
                    &att2,
                    ChunkRequest {
                        id: h.id,
                        token,
                        offset: offset as u64,
                        size: chunk_len,
                    },
                    &mut source,
                    &mut sink,
                )
                .unwrap();
            offset += chunk_len;
            token = r.next_token;
            assert!(sink.take_committed().is_none());
        }

        let completed = engine
            .commit_read(
                &mut coord,
                &att2,
                CommitRequest {
                    id: h.id,
                    token,
                    spec: read_spec,
                },
                &source,
                &mut sink,
            )
            .unwrap();
        assert_eq!(completed.committed_version, version(2));
        let mut committed = sink.take_committed().unwrap();
        assert_eq!(committed.stream_position().unwrap(), 0);
        let mut actual = Vec::new();
        committed.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, payload);

        // Same-size, same-timestamp staging corruption blocks WriteToWorkspace commit.
        let write_spec = spec_for(TransferDirection::WriteToWorkspace, b"sixteen-byte-msg");
        let staged_file = tempfile::tempfile().unwrap();
        let mut tamper = staged_file.try_clone().unwrap();
        let mut write_sink =
            PrivateSlot::new(staged_file, share(10), dest_id(30), version(1)).unwrap();
        let wh = engine
            .begin_write(&mut coord, &att2, write_spec, &mut write_sink)
            .unwrap();
        let wr = engine
            .write_chunk(
                &mut coord,
                &att2,
                ChunkRequest {
                    id: wh.id,
                    token: wh.token,
                    offset: 0,
                    size: 16,
                },
                &mut Cursor::new(b"sixteen-byte-msg"),
                &mut write_sink,
            )
            .unwrap();
        let orig_mtime = tamper.metadata().unwrap().modified().unwrap();
        tamper.seek(SeekFrom::Start(0)).unwrap();
        tamper.write_all(b"X").unwrap();
        tamper.sync_all().unwrap();
        tamper.set_modified(orig_mtime).unwrap();
        assert_eq!(
            engine
                .commit_write(
                    &mut coord,
                    &att2,
                    CommitRequest {
                        id: wh.id,
                        token: wr.next_token,
                        spec: write_spec,
                    },
                    &mut write_sink,
                )
                .unwrap_err(),
            TransferError::IntegrityMismatch
        );
        assert!(write_sink.take_committed().is_none());
    }
}
