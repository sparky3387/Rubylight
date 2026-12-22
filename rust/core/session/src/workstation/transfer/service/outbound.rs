//! Acknowledged, single-chunk window into Nightjar's private staging file.
//! No host-side copy of the complete file is needed. The receiver separately
//! rehashes its actual handle before Finish and again before publication.

use super::*;

pub(super) struct Outbound {
    spec: TransferSpec,
    id: Option<TransferId>,
    offset: u64,
    pub(super) chunk: Option<Record>,
    pub(super) proof: Option<Sha256Digest>,
}

impl Outbound {
    pub(super) fn new(spec: TransferSpec) -> Self {
        Self {
            spec,
            id: None,
            offset: 0,
            chunk: None,
            proof: None,
        }
    }

    fn check(&self, id: TransferId) -> Result<(), StorageError> {
        (self.id == Some(id))
            .then_some(())
            .ok_or(StorageError::NotFound)
    }
}

impl Write for Outbound {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.chunk.is_some()
            || self.proof.is_some()
            || self.id.is_none()
            || data.len() as u64 > self.spec.total_size.saturating_sub(self.offset)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.chunk =
            Some(Record::data(self.offset, data).map_err(|_| io::ErrorKind::InvalidInput)?);
        self.offset += data.len() as u64;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl StagingSink for Outbound {
    type Writer<'a> = &'a mut Self;

    fn verify_destination(
        &self,
        share: ShareId,
        destination: DestinationId,
        version: FileVersion,
    ) -> Result<(), StorageError> {
        if (share, destination, version)
            != (
                self.spec.share,
                self.spec.destination,
                self.spec.file_version,
            )
        {
            return Err(StorageError::VersionMismatch);
        }
        Ok(())
    }

    fn open_staging(&mut self, id: TransferId, spec: &TransferSpec) -> Result<(), StorageError> {
        if self.id.is_some()
            || self.spec != *spec
            || self.offset != 0
            || spec.direction != TransferDirection::ReadFromWorkspace
        {
            return Err(StorageError::VersionMismatch);
        }
        self.id = Some(id);
        Ok(())
    }

    fn staged_len(&self, id: TransferId) -> Result<u64, StorageError> {
        self.check(id)?;
        Ok(self.offset)
    }

    fn open_staging_writer(
        &mut self,
        id: TransferId,
        offset: u64,
    ) -> Result<Self::Writer<'_>, StorageError> {
        self.check(id)?;
        if self.offset != offset || self.proof.is_some() || self.chunk.is_some() {
            return Err(StorageError::OffsetMismatch);
        }
        Ok(self)
    }

    fn seal_and_hash(&mut self, id: TransferId) -> Result<Sha256Digest, StorageError> {
        self.check(id)?;
        if self.offset != self.spec.total_size || self.chunk.is_some() {
            return Err(StorageError::SizeMismatch);
        }
        self.proof.ok_or(StorageError::Interrupted)
    }

    fn commit_staging(
        &mut self,
        id: TransferId,
        spec: &TransferSpec,
        verified: Sha256Digest,
    ) -> Result<FileVersion, StorageError> {
        if self.spec != *spec
            || verified != self.spec.expected_sha256
            || self.seal_and_hash(id)? != verified
        {
            return Err(StorageError::VersionMismatch);
        }
        self.id = None;
        Ok(self.spec.file_version)
    }

    fn abort_staging(&mut self, id: TransferId) {
        if self.id == Some(id) {
            self.id = None;
            self.chunk = None;
            self.proof = None;
        }
    }
}
