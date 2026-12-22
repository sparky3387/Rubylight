//! Match the file selected on each side without putting a stable file
//! identifier, content hash or local path in a binding message.

use super::{
    BODY, Client, Context, DIRECT_FILE_KIND, Error, Pending, REQUEST_LEN, Request, Response,
    Result, Verified, files, number,
};
use hmac::Mac;
use subtle::ConstantTimeEq;

#[derive(Clone, Copy)]
pub struct FileClaim {
    resume: bool,
    direction: files::Direction,
    challenge: [u8; 16],
    offset: u64,
    tag: [u8; 16],
}

/// Authenticated `RWBN` kind `11` (`DIRECT_FILE_KIND`) claim for starting a
/// direct shared-folder `RWFT` transfer without a clipboard offer. Commits
/// `(share_id, source_id, version, destination_id, size, sha256, direction,
/// policy_revision, offset == 0, challenge)` under the TLS exporter without
/// exposing raw identifiers or digests on the wire.
#[derive(Clone, Copy)]
pub struct DirectFileClaim {
    direction: files::Direction,
    challenge: [u8; 16],
    offset: u64,
    tag: [u8; 16],
}

impl DirectFileClaim {
    pub fn direction(self) -> files::Direction {
        self.direction
    }

    pub fn offset(self) -> u64 {
        self.offset
    }

    pub fn challenge(self) -> [u8; 16] {
        self.challenge
    }

    fn from_selection(
        ctx: &Context,
        request: files::Request,
        policy_revision: u64,
    ) -> Result<Self> {
        request.validate().map_err(|_| Error::Invalid)?;
        if request.offset != 0 || policy_revision == 0 {
            return Err(Error::Invalid);
        }
        let file = request.file;
        let mut mac = ctx.mac(
            4,
            &[DIRECT_FILE_KIND, file.direction as u8],
            &request.challenge,
        );
        for value in [
            request.offset,
            file.share,
            file.source,
            file.version,
            file.destination,
            file.size,
        ] {
            mac.update(&value.to_le_bytes());
        }
        mac.update(&file.sha256);
        mac.update(&policy_revision.to_le_bytes());
        let mut tag = [0; 16];
        tag.copy_from_slice(&mac.finalize().into_bytes()[..16]);
        Ok(Self {
            direction: file.direction,
            challenge: request.challenge,
            offset: request.offset,
            tag,
        })
    }

    pub(super) fn write(self, bytes: &mut [u8; BODY]) -> (u8, [u8; 16]) {
        bytes[6] = self.direction as u8;
        bytes[40..48].copy_from_slice(&self.offset.to_le_bytes());
        bytes[48..64].copy_from_slice(&self.tag);
        (DIRECT_FILE_KIND, self.challenge)
    }

    pub(super) fn read(raw: &[u8; REQUEST_LEN]) -> Result<Self> {
        if raw[5] != DIRECT_FILE_KIND {
            return Err(Error::Invalid);
        }
        let offset = number(raw, 40);
        if offset != 0 {
            return Err(Error::Invalid);
        }
        let direction = match raw[6] {
            1 => files::Direction::Download,
            2 => files::Direction::Upload,
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            direction,
            challenge: raw[24..40].try_into().expect("fixed challenge"),
            offset,
            tag: raw[48..64].try_into().expect("fixed selection tag"),
        })
    }
}

impl FileClaim {
    pub fn resume(self) -> bool {
        self.resume
    }

    pub fn direction(self) -> files::Direction {
        self.direction
    }

    fn from_selection(ctx: &Context, request: files::Request, resume: bool) -> Result<Self> {
        request.validate().map_err(|_| Error::Invalid)?;
        if !resume && request.offset != 0 {
            return Err(Error::Invalid);
        }
        let file = request.file;
        let mut mac = ctx.mac(4, &[kind(resume), file.direction as u8], &request.challenge);
        for value in [
            request.offset,
            file.share,
            file.source,
            file.version,
            file.destination,
            file.size,
        ] {
            mac.update(&value.to_le_bytes());
        }
        mac.update(&file.sha256);
        let mut tag = [0; 16];
        tag.copy_from_slice(&mac.finalize().into_bytes()[..16]);
        Ok(Self {
            resume,
            direction: file.direction,
            challenge: request.challenge,
            offset: request.offset,
            tag,
        })
    }

    pub(super) fn write(self, bytes: &mut [u8; BODY]) -> (u8, [u8; 16]) {
        bytes[6] = self.direction as u8;
        bytes[40..48].copy_from_slice(&self.offset.to_le_bytes());
        bytes[48..64].copy_from_slice(&self.tag);
        (kind(self.resume), self.challenge)
    }

    pub(super) fn read(raw: &[u8; REQUEST_LEN]) -> Result<Self> {
        let resume = raw[5] == 8;
        let offset = number(raw, 40);
        if (!resume && offset != 0) || offset > files::MAX_SIZE {
            return Err(Error::Invalid);
        }
        let direction = match raw[6] {
            1 => files::Direction::Download,
            2 => files::Direction::Upload,
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            resume,
            direction,
            challenge: raw[24..40].try_into().expect("fixed challenge"),
            offset,
            tag: raw[48..64].try_into().expect("fixed selection tag"),
        })
    }
}

fn kind(resume: bool) -> u8 {
    if resume { 8 } else { 7 }
}

/// Fresh per authenticated request, including the TLS exporter, bind
/// sequence, challenge, kind, direction and object claim. Either peer can
/// identify the stream even if a successful bind reply is lost. Knowing
/// this ID neither authenticates the reply nor derives the transfer key.
pub(super) fn paired_stream_id(ctx: &Context, raw: &[u8; REQUEST_LEN]) -> Option<[u8; 16]> {
    if !matches!(raw[5], 7 | 8 | DIRECT_FILE_KIND) {
        return None;
    }
    let tag = ctx.mac(7, raw, &[]).finalize().into_bytes();
    let id = tag[..16].try_into().expect("fixed file stream id");
    (id != [0; 16]).then_some(id)
}

impl Client {
    /// Retain the approved reference locally until the matching reply arrives.
    /// Uses `RWBN` kind `7` (clipboard-offer start) or kind `8` (resume).
    pub fn begin_file(
        &mut self,
        request: files::Request,
        resume: bool,
    ) -> Result<(Pending, [u8; REQUEST_LEN])> {
        let claim = FileClaim::from_selection(&self.context, request, resume)?;
        self.begin_selected(Request::File(claim), Some(request))
    }

    /// Bind a direct shared-folder transfer (`RWBN` kind `11`) against an
    /// explicit nonzero host `policy_revision`, retaining the approved file
    /// reference locally until the matching reply arrives. Never emits
    /// clipboard-offer kind `7`.
    pub fn begin_direct_file(
        &mut self,
        request: files::Request,
        policy_revision: u64,
    ) -> Result<(Pending, [u8; REQUEST_LEN])> {
        let claim = DirectFileClaim::from_selection(&self.context, request, policy_revision)?;
        self.begin_selected(Request::DirectFile(claim), Some(request))
    }
}

impl Verified<'_> {
    /// Use a fresh, connection-bound ID for a paired file acceptance.
    pub fn file_stream_id(&self) -> Result<[u8; 16]> {
        paired_stream_id(self.context, &self.raw).ok_or(Error::Invalid)
    }

    /// Match a host-held candidate against this connection's authenticated
    /// resume claim. No channel or response is created during selection.
    pub fn matches_resume_file(&self, file: files::File) -> bool {
        self.file_request(file, true).is_ok()
    }

    fn file_request(&self, file: files::File, resume: bool) -> Result<files::Request> {
        let Request::File(claim) = self.kind else {
            return Err(Error::Invalid);
        };
        if claim.resume != resume || claim.direction != file.direction {
            return Err(Error::Denied);
        }
        let request = files::Request {
            challenge: claim.challenge,
            file,
            offset: claim.offset,
        };
        let local = FileClaim::from_selection(self.context, request, resume)?;
        if !bool::from(local.tag.ct_eq(&claim.tag)) {
            return Err(Error::Stale);
        }
        Ok(request)
    }

    /// Resolve against the host's own current offer or paused job (`RWBN` kind
    /// `7` for clipboard-offer start or kind `8` for resume). Never accepts
    /// direct-file kind `11`. The caller keeps the reply private until storage
    /// and live grants have been checked.
    pub fn file(
        self,
        id: [u8; 16],
        file: files::File,
        resume: bool,
    ) -> Result<(files::Request, files::Channel, Response)> {
        let request = self.file_request(file, resume)?;
        let (mut secret, reply) = self.prepare(id, file.direction as u8)?;
        let (channel, _) = files::Channel::pair(
            &mut secret,
            id,
            &self.context.token,
            self.context.generation,
            request,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((request, channel, reply))
    }

    /// Resolve a direct shared-folder transfer (`RWBN` kind `11`) against the
    /// host's locally approved file and live `policy_revision`. Never accepts
    /// clipboard-offer kind `7` or resume kind `8`.
    pub fn direct_file(
        self,
        id: [u8; 16],
        file: files::File,
        policy_revision: u64,
    ) -> Result<(files::Request, files::Channel, Response)> {
        let Request::DirectFile(claim) = self.kind else {
            return Err(Error::Invalid);
        };
        if claim.direction != file.direction {
            return Err(Error::Denied);
        }
        if claim.offset != 0 || policy_revision == 0 {
            return Err(Error::Invalid);
        }
        let request = files::Request {
            challenge: claim.challenge,
            file,
            offset: 0,
        };
        let local = DirectFileClaim::from_selection(self.context, request, policy_revision)?;
        if !bool::from(local.tag.ct_eq(&claim.tag)) {
            return Err(Error::Stale);
        }
        let (mut secret, reply) = self.prepare(id, file.direction as u8)?;
        let (channel, _) = files::Channel::pair(
            &mut secret,
            id,
            &self.context.token,
            self.context.generation,
            request,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((request, channel, reply))
    }
}
