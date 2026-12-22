//! Private Work video key agreement. One authenticated member attachment
//! binds the existing AES-GCM video packetizer and receiver to a single
//! selection of pinned tracks, geometry and presentation metadata. Version 2
//! also binds one approved saved application to each pinned feed; version 3
//! further binds a worker-observed monitor topology.

use hmac::{Hmac, Mac};
use rubylight_native_api::workspace::Topology;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const DOMAIN: &[u8; 4] = b"RWVS";
const VERSION: u8 = 1;
const WORKSPACE_VERSION: u8 = 2;
const TOPOLOGY_VERSION: u8 = 3;
const MAX_DIMENSION: u32 = 16384;
const BASE_SPAN: u64 = 0x7fff_ffff;

pub const MAX_TRACKS: usize = 32;
pub const PACKET_SIZE: usize = 1392;

/// Errors contain neither keys, identifiers, attachment material nor geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Denied,
    Stale,
    Unavailable,
    Conflict,
}

/// One presentation-bound video request from the receiving attachment.
/// The challenge is fresh for each local binding.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub challenge: [u8; 16],
    pub selection: u64,
    pub presentation: u64,
    pub revision: u64,
    pub viewer: bool,
}

impl Request {
    pub fn validate(&self) -> Result<(), Error> {
        if self.challenge == [0; 16]
            || self.selection == 0
            || self.presentation == 0
            || self.revision == 0
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// One pinned window track. Width and height are the client area; the video
/// dimensions are those negotiated before chroma packing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Track {
    pub window: u64,
    pub incarnation: u64,
    pub base: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_pct: u16,
    pub video_width: u32,
    pub video_height: u32,
    pub format: u32,
    pub colorspace: u8,
    pub hdr: bool,
    pub packing: u8,
    pub full_range: bool,
}

fn is_video_format(format: u32) -> bool {
    matches!(
        format,
        0x0001 | 0x0004 | 0x0100 | 0x0200 | 0x0400 | 0x0800 | 0x1000 | 0x2000
    )
}

fn is_ten_bit(format: u32) -> bool {
    matches!(format, 0x0200 | 0x0800 | 0x2000)
}

fn packing_supported(format: u32, packing: u8) -> bool {
    if !rubylight_protocol::packed444::supported(packing) {
        return false;
    }
    let codec = match format {
        0x0100 | 0x0200 => 1,
        0x1000 | 0x2000 => 2,
        _ => 0,
    };
    rubylight_protocol::packed444::mode_bit(codec, is_ten_bit(format)) != 0
}

impl Track {
    pub fn validate(&self) -> Result<(), Error> {
        let dimension = |value: u32| (1..=MAX_DIMENSION).contains(&value);
        let end_fits = |start: i32, length: u32| {
            i32::try_from(length)
                .ok()
                .and_then(|length| start.checked_add(length))
                .is_some()
        };
        if self.window == 0
            || self.incarnation == 0
            || self.base.checked_add(BASE_SPAN).is_none()
            || !dimension(self.width)
            || !dimension(self.height)
            || !dimension(self.video_width)
            || !dimension(self.video_height)
            || !end_fits(self.x, self.width)
            || !end_fits(self.y, self.height)
            || !(50..=500).contains(&self.scale_pct)
            || !is_video_format(self.format)
            || self.colorspace > 2
        {
            return Err(Error::Invalid);
        }
        if self.hdr && (!is_ten_bit(self.format) || self.colorspace != 2) {
            return Err(Error::Invalid);
        }
        if self.packing != 0
            && (!packing_supported(self.format, self.packing)
                || rubylight_protocol::packed444::Geometry::new(
                    self.video_width,
                    self.video_height,
                )
                .is_none())
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

fn attachment_digest(token: &str) -> Result<[u8; 32], Error> {
    if token.is_empty()
        || token.len() > 128
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Invalid);
    }
    Ok(Sha256::digest(token.as_bytes()).into())
}

/// One approved saved application bound to a pinned workspace feed. `id` is
/// nonzero and unique within the subscription; `reopen` is absent or an
/// opaque nonzero reopen reference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Application {
    pub id: u64,
    pub reopen: Option<u64>,
}

/// Keep the authenticated description and the bytes bound into every
/// per-window key identical. The caller validates the list before encoding.
pub(crate) fn describe(
    tracks: &[Track],
    applications: &[Application],
    topology: Option<&[u8]>,
    mut emit: impl FnMut(&[u8]),
) {
    emit(&[tracks.len() as u8]);
    for track in tracks {
        emit(&track.window.to_le_bytes());
        emit(&track.incarnation.to_le_bytes());
        emit(&track.base.to_le_bytes());
        emit(&track.x.to_le_bytes());
        emit(&track.y.to_le_bytes());
        emit(&track.width.to_le_bytes());
        emit(&track.height.to_le_bytes());
        emit(&track.scale_pct.to_le_bytes());
        emit(&track.video_width.to_le_bytes());
        emit(&track.video_height.to_le_bytes());
        emit(&track.format.to_le_bytes());
        emit(&[track.colorspace]);
        emit(&[track.hdr as u8]);
        emit(&[track.packing]);
        emit(&[track.full_range as u8]);
    }
    for application in applications {
        emit(&application.id.to_le_bytes());
        emit(&application.reopen.unwrap_or(0).to_le_bytes());
    }
    if let Some(topology) = topology {
        emit(topology);
    }
}

#[allow(clippy::too_many_arguments)]
fn derive_key_prefix(
    version: u8,
    secret: &[u8; 32],
    id: [u8; 16],
    attachment: [u8; 32],
    generation: u64,
    request: Request,
    tracks: &[Track],
    applications: &[Application],
    topology: Option<&[u8]>,
) -> Hmac<Sha256> {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("HMAC accepts a 32-byte key");
    mac.update(DOMAIN);
    mac.update(&[version]);
    mac.update(&id);
    mac.update(&attachment);
    mac.update(&generation.to_le_bytes());
    mac.update(&request.challenge);
    mac.update(&request.selection.to_le_bytes());
    mac.update(&request.presentation.to_le_bytes());
    mac.update(&request.revision.to_le_bytes());
    mac.update(&[request.viewer as u8]);
    let apps = if matches!(version, WORKSPACE_VERSION | TOPOLOGY_VERSION) {
        applications
    } else {
        &[]
    };
    let displays = (version == TOPOLOGY_VERSION)
        .then(|| topology.expect("v3 key derivation requires topology"));
    describe(tracks, apps, displays, |bytes| mac.update(bytes));
    mac
}

fn finish_key(mut mac: Hmac<Sha256>, index: usize) -> Zeroizing<[u8; 16]> {
    mac.update(&[index as u8]);
    let material = Zeroizing::new(<[u8; 32]>::from(mac.finalize().into_bytes()));
    let mut key = [0u8; 16];
    key.copy_from_slice(&material[..16]);
    Zeroizing::new(key)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn derive_key(
    version: u8,
    secret: &[u8; 32],
    id: [u8; 16],
    attachment: [u8; 32],
    generation: u64,
    request: Request,
    tracks: &[Track],
    applications: &[Application],
    topology: Option<&[u8]>,
    index: usize,
) -> Zeroizing<[u8; 16]> {
    let mac = derive_key_prefix(
        version,
        secret,
        id,
        attachment,
        generation,
        request,
        tracks,
        applications,
        topology,
    );
    finish_key(mac, index)
}

/// One derived stream key for the existing AES-GCM video packetizer and
/// receiver. The key is wiped on drop and cannot be cloned or formatted.
pub struct Stream {
    pub track: Track,
    pub key: Zeroizing<[u8; 16]>,
}

/// One-shot handoff through the authenticated owner attachment only. Neither
/// endpoint can clone, serialize or log the invitation keys through this API.
pub struct Invitation {
    receiver: Vec<Stream>,
    attachment: Zeroizing<[u8; 32]>,
    generation: u64,
    request: Request,
    version: u8,
    applications: Vec<Application>,
    topology: Option<Topology>,
}

impl Invitation {
    /// Called once in process with fresh random key material per binding. The
    /// secret is cleared on every path, including validation failures.
    pub fn issue(
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
    ) -> Result<(Vec<Stream>, Self), Error> {
        Self::issue_inner(
            VERSION,
            secret,
            id,
            attachment,
            generation,
            request,
            tracks,
            &[],
            None,
        )
    }

    /// Issue a controller-only workspace subscription binding one approved
    /// saved application to each pinned track in order. The secret is cleared
    /// on every path, including validation failures.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_for_workspace(
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
        applications: &[Application],
    ) -> Result<(Vec<Stream>, Self), Error> {
        Self::issue_inner(
            WORKSPACE_VERSION,
            secret,
            id,
            attachment,
            generation,
            request,
            tracks,
            applications,
            None,
        )
    }

    /// Issue a controller-only workspace subscription binding one approved
    /// saved application to each pinned track in order together with a
    /// worker-observed monitor topology. The secret is cleared on every path,
    /// including validation failures.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_with_topology(
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
        applications: &[Application],
        topology: &Topology,
    ) -> Result<(Vec<Stream>, Self), Error> {
        Self::issue_inner(
            TOPOLOGY_VERSION,
            secret,
            id,
            attachment,
            generation,
            request,
            tracks,
            applications,
            Some(topology),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_inner(
        version: u8,
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
        applications: &[Application],
        topology: Option<&Topology>,
    ) -> Result<(Vec<Stream>, Self), Error> {
        let secret = Zeroizing::new(std::mem::take(secret));
        if id == [0; 16] || generation == 0 || *secret == [0; 32] {
            return Err(Error::Invalid);
        }
        request.validate()?;
        let has_applications = matches!(version, WORKSPACE_VERSION | TOPOLOGY_VERSION);
        if has_applications && (request.viewer || applications.len() != tracks.len()) {
            return Err(Error::Invalid);
        }
        let has_topology = version == TOPOLOGY_VERSION;
        if has_topology != topology.is_some() {
            return Err(Error::Invalid);
        }
        if !(1..=MAX_TRACKS).contains(&tracks.len()) {
            return Err(Error::Invalid);
        }
        let mut seen_windows = [0u64; MAX_TRACKS];
        for (i, track) in tracks.iter().enumerate() {
            track.validate()?;
            if seen_windows[..i].contains(&track.window) {
                return Err(Error::Invalid);
            }
            seen_windows[i] = track.window;
        }
        if has_applications {
            let mut seen_ids = [0u64; MAX_TRACKS];
            for (i, application) in applications.iter().enumerate() {
                if application.id == 0
                    || application.reopen == Some(0)
                    || seen_ids[..i].contains(&application.id)
                {
                    return Err(Error::Invalid);
                }
                seen_ids[i] = application.id;
            }
        }
        let attachment = attachment_digest(attachment)?;
        let encoded_topology = topology.map(Topology::encode);
        let base_mac = derive_key_prefix(
            version,
            &secret,
            id,
            attachment,
            generation,
            request,
            tracks,
            applications,
            encoded_topology.as_deref(),
        );
        let mut sender = Vec::with_capacity(tracks.len());
        let mut receiver = Vec::with_capacity(tracks.len());
        for (index, track) in tracks.iter().enumerate() {
            let key = finish_key(base_mac.clone(), index);
            let receiver_key = Zeroizing::new(*key);
            sender.push(Stream { track: *track, key });
            receiver.push(Stream {
                track: *track,
                key: receiver_key,
            });
        }
        Ok((
            sender,
            Self {
                receiver,
                attachment: Zeroizing::new(attachment),
                generation,
                request,
                version,
                applications: if has_applications {
                    applications.to_vec()
                } else {
                    Vec::new()
                },
                topology: topology.cloned(),
            },
        ))
    }

    pub fn accept(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Vec<Stream>, Error> {
        let accepted = self.accept_inner(VERSION, attachment, generation, request)?;
        Ok(accepted.receiver)
    }

    pub fn accept_for_workspace(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Vec<(Stream, Application)>, Error> {
        let accepted = self.accept_inner(WORKSPACE_VERSION, attachment, generation, request)?;
        let Invitation {
            receiver,
            applications,
            ..
        } = accepted;
        Ok(receiver.into_iter().zip(applications).collect())
    }

    pub fn accept_with_topology(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<(Vec<(Stream, Application)>, Topology), Error> {
        let accepted = self.accept_inner(TOPOLOGY_VERSION, attachment, generation, request)?;
        let Invitation {
            receiver,
            applications,
            topology,
            ..
        } = accepted;
        let topology = topology.ok_or(Error::Invalid)?;
        Ok((receiver.into_iter().zip(applications).collect(), topology))
    }

    fn accept_inner(
        self,
        version: u8,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Self, Error> {
        let digest = attachment_digest(attachment)?;
        if self.version != version {
            return Err(Error::Invalid);
        }
        let bound: &[u8] = &self.attachment[..];
        if self.generation != generation
            || self.request != request
            || !bool::from(bound.ct_eq(&digest[..]))
        {
            return Err(Error::Stale);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "local-test-attachment";
    const ID: [u8; 16] = [1; 16];
    const GENERATION: u64 = 3;
    const SECRET: u8 = 9;
    const CHALLENGE: [u8; 16] = [4; 16];
    const SELECTION: u64 = 5;
    const PRESENTATION: u64 = 6;
    const REVISION: u64 = 7;

    fn request() -> Request {
        Request {
            challenge: CHALLENGE,
            selection: SELECTION,
            presentation: PRESENTATION,
            revision: REVISION,
            viewer: true,
        }
    }

    fn track(window: u64) -> Track {
        Track {
            window,
            incarnation: 12,
            base: 0,
            x: -5,
            y: 7,
            width: 1280,
            height: 720,
            scale_pct: 100,
            video_width: 1920,
            video_height: 1080,
            format: 0x100,
            colorspace: 1,
            hdr: false,
            packing: 0,
            full_range: false,
        }
    }

    fn tracks() -> Vec<Track> {
        vec![
            track(11),
            Track {
                window: 13,
                incarnation: 14,
                base: 15,
                x: 0,
                y: 0,
                width: 640,
                height: 360,
                scale_pct: 150,
                video_width: 1280,
                video_height: 720,
                format: 0x200,
                colorspace: 2,
                hdr: true,
                packing: 1,
                full_range: true,
            },
        ]
    }

    fn issue_with(
        secret: u8,
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
    ) -> Result<(Vec<Stream>, Invitation), Error> {
        let mut key = [secret; 32];
        let issued = Invitation::issue(&mut key, id, attachment, generation, request, tracks);
        assert_eq!(key, [0; 32]);
        issued
    }

    fn issue() -> (Vec<Stream>, Invitation) {
        issue_with(SECRET, ID, OWNER, GENERATION, request(), &tracks()).unwrap()
    }

    fn workspace_request() -> Request {
        Request {
            viewer: false,
            ..request()
        }
    }

    fn applications() -> Vec<Application> {
        vec![
            Application {
                id: 0x11,
                reopen: Some(0x22),
            },
            Application {
                id: 0x33,
                reopen: None,
            },
        ]
    }

    fn issue_workspace_with(
        secret: u8,
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
        applications: &[Application],
    ) -> Result<(Vec<Stream>, Invitation), Error> {
        let mut key = [secret; 32];
        let issued = Invitation::issue_for_workspace(
            &mut key,
            id,
            attachment,
            generation,
            request,
            tracks,
            applications,
        );
        assert_eq!(key, [0; 32]);
        issued
    }

    fn issue_workspace() -> (Vec<Stream>, Invitation) {
        issue_workspace_with(
            SECRET,
            ID,
            OWNER,
            GENERATION,
            workspace_request(),
            &tracks(),
            &applications(),
        )
        .unwrap()
    }

    fn error<T>(result: Result<T, Error>) -> Error {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error,
        }
    }

    #[test]
    fn request_and_track_validation_bounds() {
        request().validate().unwrap();
        for changed in [
            Request {
                challenge: [0; 16],
                ..request()
            },
            Request {
                selection: 0,
                ..request()
            },
            Request {
                presentation: 0,
                ..request()
            },
            Request {
                revision: 0,
                ..request()
            },
        ] {
            assert_eq!(error(changed.validate()), Error::Invalid);
        }
        Request {
            viewer: false,
            ..request()
        }
        .validate()
        .unwrap();

        for track in tracks() {
            track.validate().unwrap();
        }
        let base = track(11);
        let max_base = u64::MAX - BASE_SPAN;
        for valid in [
            Track { base: 0, ..base },
            Track {
                base: max_base,
                ..base
            },
            Track {
                x: i32::MIN,
                ..base
            },
            Track {
                x: i32::MAX - 16384,
                width: 16384,
                ..base
            },
            Track {
                width: 1,
                height: 1,
                ..base
            },
            Track {
                width: MAX_DIMENSION,
                height: MAX_DIMENSION,
                video_width: MAX_DIMENSION,
                video_height: MAX_DIMENSION,
                ..base
            },
            Track {
                scale_pct: 50,
                ..base
            },
            Track {
                scale_pct: 500,
                ..base
            },
            Track {
                colorspace: 0,
                ..base
            },
            Track {
                colorspace: 2,
                ..base
            },
            Track {
                format: 0x200,
                colorspace: 2,
                hdr: true,
                packing: rubylight_protocol::packed444::VERSION,
                ..base
            },
            Track {
                format: 0x2000,
                colorspace: 2,
                hdr: true,
                packing: rubylight_protocol::packed444::LAYERED_VERSION,
                ..base
            },
        ] {
            valid.validate().unwrap();
        }
        for invalid in [
            Track { window: 0, ..base },
            Track {
                incarnation: 0,
                ..base
            },
            Track {
                base: max_base + 1,
                ..base
            },
            Track { width: 0, ..base },
            Track { height: 0, ..base },
            Track {
                width: MAX_DIMENSION + 1,
                ..base
            },
            Track {
                height: MAX_DIMENSION + 1,
                ..base
            },
            Track {
                video_width: 0,
                ..base
            },
            Track {
                video_height: MAX_DIMENSION + 1,
                ..base
            },
            Track {
                x: i32::MAX - 16383,
                width: 16384,
                ..base
            },
            Track {
                y: i32::MAX,
                height: 1,
                ..base
            },
            Track {
                scale_pct: 49,
                ..base
            },
            Track {
                scale_pct: 501,
                ..base
            },
            Track {
                colorspace: 3,
                ..base
            },
            Track { format: 0, ..base },
            Track {
                format: 0x4000,
                ..base
            },
            Track {
                format: 0x10000,
                ..base
            },
            Track { packing: 3, ..base },
        ] {
            assert_eq!(error(invalid.validate()), Error::Invalid);
        }

        // HDR needs both a 10-bit format and colorspace 2.
        for non_hdr in [
            Track {
                hdr: true,
                colorspace: 2,
                ..base
            },
            Track {
                format: 0x200,
                colorspace: 1,
                hdr: true,
                ..base
            },
            Track {
                format: 0x2000,
                colorspace: 0,
                hdr: true,
                ..base
            },
        ] {
            assert_eq!(error(non_hdr.validate()), Error::Invalid);
        }
        for (format, packing, ok) in [
            (0x0001, 1, false),
            (0x0004, 2, false),
            (0x0100, 1, true),
            (0x0200, 2, true),
            (0x0400, 1, false),
            (0x0800, 2, false),
            (0x1000, 1, true),
            (0x2000, 2, true),
            (0x0100, 3, false),
            (0x0100, 255, false),
        ] {
            let track = Track {
                format,
                colorspace: if format == 0x2000 { 2 } else { 0 },
                hdr: format == 0x2000,
                packing,
                ..base
            };
            assert_eq!(track.validate().is_ok(), ok, "{format:#x} {packing}");
        }
    }

    #[test]
    fn issue_validates_all_inputs_and_clears_the_secret() {
        let valid_tracks = tracks();
        let long = "a".repeat(129);
        let max = "a".repeat(128);
        let empty: &[Track] = &[];
        let valid_slice = valid_tracks.as_slice();
        for (secret, id, token, generation, request, tracks) in [
            (0, ID, OWNER, GENERATION, request(), valid_slice),
            (SECRET, [0; 16], OWNER, GENERATION, request(), valid_slice),
            (SECRET, ID, "", GENERATION, request(), valid_slice),
            (
                SECRET,
                ID,
                long.as_str(),
                GENERATION,
                request(),
                valid_slice,
            ),
            (
                SECRET,
                ID,
                "not a token",
                GENERATION,
                request(),
                valid_slice,
            ),
            (SECRET, ID, OWNER, 0, request(), valid_slice),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                Request {
                    challenge: [0; 16],
                    ..request()
                },
                valid_slice,
            ),
            (SECRET, ID, OWNER, GENERATION, request(), empty),
        ] {
            assert_eq!(
                error(issue_with(secret, id, token, generation, request, tracks)),
                Error::Invalid
            );
        }
        let mut duplicate = valid_tracks.clone();
        duplicate[1].window = duplicate[0].window;
        assert_eq!(
            error(issue_with(
                SECRET,
                ID,
                OWNER,
                GENERATION,
                request(),
                &duplicate
            )),
            Error::Invalid
        );
        let mut invalid = valid_tracks.clone();
        invalid[0].width = 0;
        assert_eq!(
            error(issue_with(
                SECRET,
                ID,
                OWNER,
                GENERATION,
                request(),
                &invalid
            )),
            Error::Invalid
        );

        let max_tracks: Vec<_> = (1..=MAX_TRACKS as u64).map(track).collect();
        let (sender, invitation) =
            issue_with(SECRET, ID, &max, GENERATION, request(), &max_tracks).unwrap();
        assert_eq!(sender.len(), MAX_TRACKS);
        assert_eq!(
            invitation
                .accept(&max, GENERATION, request())
                .unwrap()
                .len(),
            MAX_TRACKS
        );

        let too_many: Vec<_> = (1..=(MAX_TRACKS as u64 + 1)).map(track).collect();
        assert_eq!(
            error(issue_with(
                SECRET,
                ID,
                OWNER,
                GENERATION,
                request(),
                &too_many
            )),
            Error::Invalid
        );
    }

    #[test]
    fn independent_ring_matches_fixed_vector() {
        use ring::{digest, hmac};

        let tracks = tracks();
        let (sender, receiver) = issue();
        let accepted = receiver.accept(OWNER, GENERATION, request()).unwrap();
        let expected_fixed = [
            "148d19f24bc090c04140fbd812d60283",
            "c42b1f4840a6695ac9480f5fd8da8c73",
        ];
        let mut context = Vec::new();
        context.extend_from_slice(DOMAIN);
        context.push(VERSION);
        context.extend_from_slice(&ID);
        context.extend_from_slice(digest::digest(&digest::SHA256, OWNER.as_bytes()).as_ref());
        context.extend_from_slice(&GENERATION.to_le_bytes());
        context.extend_from_slice(&CHALLENGE);
        context.extend_from_slice(&SELECTION.to_le_bytes());
        context.extend_from_slice(&PRESENTATION.to_le_bytes());
        context.extend_from_slice(&REVISION.to_le_bytes());
        context.push(1);
        context.push(tracks.len() as u8);
        for track in &tracks {
            context.extend_from_slice(&track.window.to_le_bytes());
            context.extend_from_slice(&track.incarnation.to_le_bytes());
            context.extend_from_slice(&track.base.to_le_bytes());
            context.extend_from_slice(&track.x.to_le_bytes());
            context.extend_from_slice(&track.y.to_le_bytes());
            context.extend_from_slice(&track.width.to_le_bytes());
            context.extend_from_slice(&track.height.to_le_bytes());
            context.extend_from_slice(&track.scale_pct.to_le_bytes());
            context.extend_from_slice(&track.video_width.to_le_bytes());
            context.extend_from_slice(&track.video_height.to_le_bytes());
            context.extend_from_slice(&track.format.to_le_bytes());
            context.push(track.colorspace);
            context.push(track.hdr as u8);
            context.push(track.packing);
            context.push(track.full_range as u8);
        }
        for (index, stream) in sender.iter().enumerate() {
            context.push(index as u8);
            let material = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &[SECRET; 32]), &context);
            let expected: [u8; 16] = material.as_ref()[..16].try_into().unwrap();
            assert_eq!(*stream.key, expected);
            assert_eq!(*accepted[index].key, expected);
            assert!(stream.track == accepted[index].track);
            assert_eq!(
                stream
                    .key
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                expected_fixed[index]
            );
            context.pop();
        }
    }

    #[test]
    fn same_inputs_repeat_keys_and_every_bound_field_changes_them() {
        let mut base_tracks = tracks();
        base_tracks[0].format = 0x200;
        base_tracks[0].colorspace = 2;
        let (first, _) = issue();
        let (second, invitation) = issue();
        let accepted = invitation.accept(OWNER, GENERATION, request()).unwrap();
        for index in 0..base_tracks.len() {
            assert_eq!(*first[index].key, *second[index].key);
            assert_eq!(*first[index].key, *accepted[index].key);
        }
        assert_ne!(*first[0].key, *first[1].key);

        let digest = attachment_digest(OWNER).unwrap();
        let key = |secret: u8,
                   id: [u8; 16],
                   attachment: [u8; 32],
                   generation: u64,
                   request: Request,
                   tracks: &[Track],
                   index: usize| {
            *derive_key(
                VERSION,
                &[secret; 32],
                id,
                attachment,
                generation,
                request,
                tracks,
                &[],
                None,
                index,
            )
        };
        let base = key(SECRET, ID, digest, GENERATION, request(), &base_tracks, 0);
        for changed in [
            key(
                SECRET + 1,
                ID,
                digest,
                GENERATION,
                request(),
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                [2; 16],
                digest,
                GENERATION,
                request(),
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                attachment_digest("different").unwrap(),
                GENERATION,
                request(),
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                digest,
                GENERATION + 1,
                request(),
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                digest,
                GENERATION,
                Request {
                    challenge: [2; 16],
                    ..request()
                },
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                digest,
                GENERATION,
                Request {
                    selection: SELECTION + 1,
                    ..request()
                },
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                digest,
                GENERATION,
                Request {
                    presentation: PRESENTATION + 1,
                    ..request()
                },
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                digest,
                GENERATION,
                Request {
                    revision: REVISION + 1,
                    ..request()
                },
                &base_tracks,
                0,
            ),
            key(
                SECRET,
                ID,
                digest,
                GENERATION,
                Request {
                    viewer: false,
                    ..request()
                },
                &base_tracks,
                0,
            ),
            key(SECRET, ID, digest, GENERATION, request(), &base_tracks, 1),
        ] {
            assert_ne!(base, changed);
        }

        let fields: [(&str, Track); 15] = [
            (
                "window",
                Track {
                    window: 12,
                    ..base_tracks[0]
                },
            ),
            (
                "incarnation",
                Track {
                    incarnation: 13,
                    ..base_tracks[0]
                },
            ),
            (
                "base",
                Track {
                    base: 1,
                    ..base_tracks[0]
                },
            ),
            (
                "x",
                Track {
                    x: -4,
                    ..base_tracks[0]
                },
            ),
            (
                "y",
                Track {
                    y: 8,
                    ..base_tracks[0]
                },
            ),
            (
                "width",
                Track {
                    width: 1279,
                    ..base_tracks[0]
                },
            ),
            (
                "height",
                Track {
                    height: 719,
                    ..base_tracks[0]
                },
            ),
            (
                "scale_pct",
                Track {
                    scale_pct: 101,
                    ..base_tracks[0]
                },
            ),
            (
                "video_width",
                Track {
                    video_width: 1919,
                    ..base_tracks[0]
                },
            ),
            (
                "video_height",
                Track {
                    video_height: 1079,
                    ..base_tracks[0]
                },
            ),
            (
                "format",
                Track {
                    format: 0x1000,
                    ..base_tracks[0]
                },
            ),
            (
                "colorspace",
                Track {
                    colorspace: 1,
                    ..base_tracks[0]
                },
            ),
            (
                "hdr",
                Track {
                    hdr: true,
                    ..base_tracks[0]
                },
            ),
            (
                "packing",
                Track {
                    packing: 1,
                    ..base_tracks[0]
                },
            ),
            (
                "full_range",
                Track {
                    full_range: true,
                    ..base_tracks[0]
                },
            ),
        ];
        for (name, changed) in fields {
            changed.validate().unwrap();
            let mut changed_tracks = base_tracks.clone();
            changed_tracks[0] = changed;
            assert_ne!(
                base,
                key(
                    SECRET,
                    ID,
                    digest,
                    GENERATION,
                    request(),
                    &changed_tracks,
                    0
                ),
                "{name}"
            );
        }
        let mut second_changed = base_tracks.clone();
        second_changed[1].incarnation += 1;
        assert_ne!(
            base,
            key(
                SECRET,
                ID,
                digest,
                GENERATION,
                request(),
                &second_changed,
                0
            )
        );
        let mut reordered = base_tracks.clone();
        reordered.swap(0, 1);
        assert_ne!(
            base,
            key(SECRET, ID, digest, GENERATION, request(), &reordered, 0)
        );
        let mut added = base_tracks.clone();
        added.push(track(21));
        assert_ne!(
            base,
            key(SECRET, ID, digest, GENERATION, request(), &added, 0)
        );
    }

    #[test]
    fn invitation_rejects_metadata_replay_and_malformed_attachment() {
        let (sender, invitation) = issue();
        let accepted = invitation.accept(OWNER, GENERATION, request()).unwrap();
        assert_eq!(accepted.len(), sender.len());
        for index in 0..sender.len() {
            assert!(accepted[index].track == sender[index].track);
            assert_eq!(*accepted[index].key, *sender[index].key);
        }

        let long = "a".repeat(129);
        for (token, generation, request) in [
            ("different", GENERATION, request()),
            (OWNER, GENERATION + 1, request()),
            (
                OWNER,
                GENERATION,
                Request {
                    challenge: [2; 16],
                    ..request()
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    selection: SELECTION + 1,
                    ..request()
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    presentation: PRESENTATION + 1,
                    ..request()
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    revision: REVISION + 1,
                    ..request()
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    viewer: false,
                    ..request()
                },
            ),
        ] {
            assert_eq!(
                error(issue().1.accept(token, generation, request)),
                Error::Stale
            );
        }
        for token in ["", long.as_str(), "not a token"] {
            assert_eq!(
                error(issue().1.accept(token, GENERATION, request())),
                Error::Invalid
            );
        }
    }

    #[test]
    fn keys_are_zeroizing_and_secret_is_redacted_by_construction() {
        let (sender, invitation) = issue();
        fn is_zeroizing(_: &Zeroizing<[u8; 16]>) {}
        is_zeroizing(&sender[0].key);
        assert!(std::mem::needs_drop::<Stream>());
        assert!(std::mem::needs_drop::<Invitation>());
        let secret_prefix: [u8; 16] = [SECRET; 16];
        let id_prefix: [u8; 16] = ID;
        let digest_prefix: [u8; 16] = attachment_digest(OWNER).unwrap()[..16].try_into().unwrap();
        for stream in &sender {
            assert_ne!(*stream.key, secret_prefix);
            assert_ne!(*stream.key, id_prefix);
            assert_ne!(*stream.key, digest_prefix);
            assert_ne!(*stream.key, [0; 16]);
        }
        assert_eq!(PACKET_SIZE, 1392);
        let _ = invitation;
    }

    #[test]
    fn independent_workspace_ring_matches_fixed_vector() {
        use ring::{digest, hmac};

        let tracks = tracks();
        let applications = applications();
        let request = workspace_request();
        let (sender, receiver) = issue_workspace();
        let accepted = receiver
            .accept_for_workspace(OWNER, GENERATION, request)
            .unwrap();
        let expected_fixed = [
            "5284751dfc94e10f72c73b76829402dc",
            "482db16e434d2f32e8279ba321dad50c",
        ];
        let mut context = Vec::new();
        context.extend_from_slice(DOMAIN);
        context.push(2);
        context.extend_from_slice(&ID);
        context.extend_from_slice(digest::digest(&digest::SHA256, OWNER.as_bytes()).as_ref());
        context.extend_from_slice(&GENERATION.to_le_bytes());
        context.extend_from_slice(&request.challenge);
        context.extend_from_slice(&request.selection.to_le_bytes());
        context.extend_from_slice(&request.presentation.to_le_bytes());
        context.extend_from_slice(&request.revision.to_le_bytes());
        context.push(request.viewer as u8);
        context.push(tracks.len() as u8);
        for track in &tracks {
            context.extend_from_slice(&track.window.to_le_bytes());
            context.extend_from_slice(&track.incarnation.to_le_bytes());
            context.extend_from_slice(&track.base.to_le_bytes());
            context.extend_from_slice(&track.x.to_le_bytes());
            context.extend_from_slice(&track.y.to_le_bytes());
            context.extend_from_slice(&track.width.to_le_bytes());
            context.extend_from_slice(&track.height.to_le_bytes());
            context.extend_from_slice(&track.scale_pct.to_le_bytes());
            context.extend_from_slice(&track.video_width.to_le_bytes());
            context.extend_from_slice(&track.video_height.to_le_bytes());
            context.extend_from_slice(&track.format.to_le_bytes());
            context.push(track.colorspace);
            context.push(track.hdr as u8);
            context.push(track.packing);
            context.push(track.full_range as u8);
        }
        for application in &applications {
            context.extend_from_slice(&application.id.to_le_bytes());
            context.extend_from_slice(&application.reopen.unwrap_or(0).to_le_bytes());
        }
        for (index, stream) in sender.iter().enumerate() {
            context.push(index as u8);
            let material = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &[SECRET; 32]), &context);
            let expected: [u8; 16] = material.as_ref()[..16].try_into().unwrap();
            assert_eq!(*stream.key, expected);
            assert_eq!(*accepted[index].0.key, expected);
            assert!(stream.track == accepted[index].0.track);
            assert!(accepted[index].1 == applications[index]);
            assert_eq!(
                stream
                    .key
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                expected_fixed[index]
            );
            context.pop();
        }
    }

    #[test]
    fn workspace_key_changes_for_every_stream_on_any_mapping_change() {
        let base_tracks = tracks();
        let base_apps = applications();
        let request = workspace_request();
        let digest = attachment_digest(OWNER).unwrap();
        let key = |tracks: &[Track], apps: &[Application], index: usize| {
            *derive_key(
                WORKSPACE_VERSION,
                &[SECRET; 32],
                ID,
                digest,
                GENERATION,
                request,
                tracks,
                apps,
                None,
                index,
            )
        };
        let base: Vec<_> = (0..base_tracks.len())
            .map(|index| key(&base_tracks, &base_apps, index))
            .collect();
        assert_ne!(base[0], base[1]);

        let (first, invitation) = issue_workspace();
        let accepted = invitation
            .accept_for_workspace(OWNER, GENERATION, request)
            .unwrap();
        for index in 0..base_tracks.len() {
            assert_eq!(*first[index].key, base[index]);
            assert_eq!(*accepted[index].0.key, base[index]);
        }

        let changed_mappings = [
            vec![
                Application {
                    id: 0x12,
                    reopen: Some(0x22),
                },
                base_apps[1],
            ],
            vec![
                base_apps[0],
                Application {
                    id: 0x34,
                    reopen: None,
                },
            ],
            vec![
                Application {
                    id: 0x11,
                    reopen: Some(0x23),
                },
                base_apps[1],
            ],
            vec![
                base_apps[0],
                Application {
                    id: 0x33,
                    reopen: Some(1),
                },
            ],
            vec![
                Application {
                    id: 0x11,
                    reopen: None,
                },
                base_apps[1],
            ],
            vec![
                base_apps[0],
                Application {
                    id: 0x33,
                    reopen: Some(0x44),
                },
            ],
            vec![base_apps[1], base_apps[0]],
        ];
        for changed in changed_mappings {
            assert!(changed != base_apps);
            for (index, original) in base.iter().enumerate() {
                assert_ne!(
                    *original,
                    key(&base_tracks, &changed, index),
                    "mapping index {index}"
                );
            }
        }
        let mut changed_tracks = base_tracks.clone();
        changed_tracks[1].incarnation += 1;
        for (index, original) in base.iter().enumerate() {
            assert_ne!(*original, key(&changed_tracks, &base_apps, index));
        }
    }

    #[test]
    fn workspace_issue_refuses_invalid_inputs_and_clears_secret() {
        let valid_tracks = tracks();
        let valid_apps = applications();
        let long = "a".repeat(129);
        let empty_tracks: &[Track] = &[];
        let empty_apps: &[Application] = &[];
        let one_app = &valid_apps[..1];
        let mut extra_apps = valid_apps.clone();
        extra_apps.push(Application {
            id: 0x44,
            reopen: None,
        });
        let mut invalid_tracks = valid_tracks.clone();
        invalid_tracks[0].width = 0;
        let mut duplicate_tracks = valid_tracks.clone();
        duplicate_tracks[1].window = duplicate_tracks[0].window;
        let zero_id_apps = vec![
            Application {
                id: 0,
                reopen: Some(1),
            },
            valid_apps[1],
        ];
        let duplicate_id_apps = vec![
            Application {
                id: 0x11,
                reopen: Some(1),
            },
            Application {
                id: 0x11,
                reopen: Some(2),
            },
        ];
        let zero_reopen_first = vec![
            Application {
                id: 0x11,
                reopen: Some(0),
            },
            valid_apps[1],
        ];
        let mut zero_reopen_second = valid_apps.clone();
        zero_reopen_second[1].reopen = Some(0);
        let viewer_request = Request {
            viewer: true,
            ..workspace_request()
        };
        for (secret, id, token, generation, request, tracks, apps) in [
            (
                0,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                [0; 16],
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                "",
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                long.as_str(),
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                "not a token",
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                0,
                workspace_request(),
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                Request {
                    challenge: [0; 16],
                    ..workspace_request()
                },
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                viewer_request,
                valid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                empty_tracks,
                empty_apps,
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                invalid_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                duplicate_tracks.as_slice(),
                valid_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                one_app,
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                extra_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                zero_id_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                duplicate_id_apps.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                zero_reopen_first.as_slice(),
            ),
            (
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                valid_tracks.as_slice(),
                zero_reopen_second.as_slice(),
            ),
        ] {
            assert_eq!(
                error(issue_workspace_with(
                    secret, id, token, generation, request, tracks, apps
                )),
                Error::Invalid
            );
        }

        let max_tracks: Vec<_> = (1..=MAX_TRACKS as u64).map(track).collect();
        let max_apps: Vec<_> = (1..=MAX_TRACKS as u64)
            .map(|index| Application {
                id: 100 + index,
                reopen: (index > 1).then_some(1000 + index),
            })
            .collect();
        let (sender, invitation) = issue_workspace_with(
            SECRET,
            ID,
            OWNER,
            GENERATION,
            workspace_request(),
            &max_tracks,
            &max_apps,
        )
        .unwrap();
        assert_eq!(sender.len(), MAX_TRACKS);
        let accepted = invitation
            .accept_for_workspace(OWNER, GENERATION, workspace_request())
            .unwrap();
        assert_eq!(accepted.len(), MAX_TRACKS);
        for index in 0..MAX_TRACKS {
            assert!(accepted[index].1 == max_apps[index]);
        }

        let too_many_tracks: Vec<_> = (1..=(MAX_TRACKS as u64 + 1)).map(track).collect();
        let too_many_apps: Vec<_> = (1..=(MAX_TRACKS as u64 + 1))
            .map(|index| Application {
                id: 200 + index,
                reopen: None,
            })
            .collect();
        assert_eq!(
            error(issue_workspace_with(
                SECRET,
                ID,
                OWNER,
                GENERATION,
                workspace_request(),
                &too_many_tracks,
                &too_many_apps,
            )),
            Error::Invalid
        );
    }

    #[test]
    fn workspace_and_v1_invitations_are_separate_and_metadata_bound() {
        let request = workspace_request();
        let (v1_sender, _) = issue_with(SECRET, ID, OWNER, GENERATION, request, &tracks()).unwrap();
        let (v2_sender, _) = issue_workspace();
        for index in 0..v1_sender.len() {
            assert_ne!(*v1_sender[index].key, *v2_sender[index].key);
        }

        let (_, v1_invitation) =
            issue_with(SECRET, ID, OWNER, GENERATION, request, &tracks()).unwrap();
        let (sender, invitation) = issue_workspace();
        let accepted = invitation
            .accept_for_workspace(OWNER, GENERATION, request)
            .unwrap();
        assert_eq!(accepted.len(), sender.len());
        for index in 0..sender.len() {
            assert!(accepted[index].0.track == sender[index].track);
            assert_eq!(*accepted[index].0.key, *sender[index].key);
            assert!(accepted[index].1 == applications()[index]);
        }
        assert_eq!(
            error(v1_invitation.accept_for_workspace(OWNER, GENERATION, request)),
            Error::Invalid
        );
        let (_, v2_invitation) = issue_workspace();
        assert_eq!(
            error(v2_invitation.accept(OWNER, GENERATION, request)),
            Error::Invalid
        );

        let long = "a".repeat(129);
        for (token, generation, changed) in [
            ("different", GENERATION, request),
            (OWNER, GENERATION + 1, request),
            (
                OWNER,
                GENERATION,
                Request {
                    challenge: [2; 16],
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    selection: SELECTION + 1,
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    presentation: PRESENTATION + 1,
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    revision: REVISION + 1,
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    viewer: true,
                    ..request
                },
            ),
        ] {
            assert_eq!(
                error(
                    issue_workspace()
                        .1
                        .accept_for_workspace(token, generation, changed)
                ),
                Error::Stale
            );
        }
        for token in ["", long.as_str(), "not a token"] {
            assert_eq!(
                error(
                    issue_workspace()
                        .1
                        .accept_for_workspace(token, GENERATION, request)
                ),
                Error::Invalid
            );
        }
    }

    fn displays() -> Vec<rubylight_native_api::workspace::Display> {
        use rubylight_native_api::workspace::{Display, Orientation};

        vec![
            Display {
                id: 1,
                x: -1920,
                y: -120,
                width: 1920,
                height: 1080,
                scale_pct: 125,
                orientation: Orientation::Landscape,
                primary: false,
            },
            Display {
                id: 2,
                x: 0,
                y: 0,
                width: 1440,
                height: 2560,
                scale_pct: 150,
                orientation: Orientation::Portrait,
                primary: true,
            },
        ]
    }

    fn topology() -> Topology {
        Topology::new(&displays()).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn issue_topology_with(
        secret: u8,
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
        tracks: &[Track],
        applications: &[Application],
        topology: &Topology,
    ) -> Result<(Vec<Stream>, Invitation), Error> {
        let mut key = [secret; 32];
        let issued = Invitation::issue_with_topology(
            &mut key,
            id,
            attachment,
            generation,
            request,
            tracks,
            applications,
            topology,
        );
        assert_eq!(key, [0; 32]);
        issued
    }

    fn issue_topology() -> (Vec<Stream>, Invitation) {
        let topo = topology();
        issue_topology_with(
            SECRET,
            ID,
            OWNER,
            GENERATION,
            workspace_request(),
            &tracks(),
            &applications(),
            &topo,
        )
        .unwrap()
    }

    #[test]
    fn independent_topology_ring_matches_fixed_vector() {
        use ring::{digest, hmac};
        use rubylight_native_api::workspace::Orientation;

        let tracks = tracks();
        let applications = applications();
        let displays = displays();
        let topo = Topology::new(&displays).unwrap();
        let request = workspace_request();
        let (sender, receiver) = issue_topology();
        let (accepted_streams, accepted_topology) = receiver
            .accept_with_topology(OWNER, GENERATION, request)
            .unwrap();
        let expected_fixed = [
            "3b6c4d95e2e584c1a4e08ef55f5a4242",
            "4b08dcb7365052cb1629ea4fd65d4d0f",
        ];

        let mut encoded_topology = Vec::with_capacity(1 + displays.len() * 24);
        encoded_topology.push(displays.len() as u8);
        for display in &displays {
            encoded_topology.extend_from_slice(&display.id.to_le_bytes());
            encoded_topology.extend_from_slice(&display.x.to_le_bytes());
            encoded_topology.extend_from_slice(&display.y.to_le_bytes());
            encoded_topology
                .extend_from_slice(&u16::try_from(display.width).unwrap().to_le_bytes());
            encoded_topology
                .extend_from_slice(&u16::try_from(display.height).unwrap().to_le_bytes());
            encoded_topology.extend_from_slice(&display.scale_pct.to_le_bytes());
            let orientation = match display.orientation {
                Orientation::Landscape => 0u8,
                Orientation::Portrait => 1,
                Orientation::LandscapeFlipped => 2,
                Orientation::PortraitFlipped => 3,
            };
            encoded_topology.push(orientation);
            encoded_topology.push(display.primary as u8);
        }
        assert_eq!(topo.encode(), encoded_topology);

        let mut context = Vec::new();
        context.extend_from_slice(DOMAIN);
        context.push(3);
        context.extend_from_slice(&ID);
        context.extend_from_slice(digest::digest(&digest::SHA256, OWNER.as_bytes()).as_ref());
        context.extend_from_slice(&GENERATION.to_le_bytes());
        context.extend_from_slice(&request.challenge);
        context.extend_from_slice(&request.selection.to_le_bytes());
        context.extend_from_slice(&request.presentation.to_le_bytes());
        context.extend_from_slice(&request.revision.to_le_bytes());
        context.push(request.viewer as u8);
        context.push(tracks.len() as u8);
        for track in &tracks {
            context.extend_from_slice(&track.window.to_le_bytes());
            context.extend_from_slice(&track.incarnation.to_le_bytes());
            context.extend_from_slice(&track.base.to_le_bytes());
            context.extend_from_slice(&track.x.to_le_bytes());
            context.extend_from_slice(&track.y.to_le_bytes());
            context.extend_from_slice(&track.width.to_le_bytes());
            context.extend_from_slice(&track.height.to_le_bytes());
            context.extend_from_slice(&track.scale_pct.to_le_bytes());
            context.extend_from_slice(&track.video_width.to_le_bytes());
            context.extend_from_slice(&track.video_height.to_le_bytes());
            context.extend_from_slice(&track.format.to_le_bytes());
            context.push(track.colorspace);
            context.push(track.hdr as u8);
            context.push(track.packing);
            context.push(track.full_range as u8);
        }
        for application in &applications {
            context.extend_from_slice(&application.id.to_le_bytes());
            context.extend_from_slice(&application.reopen.unwrap_or(0).to_le_bytes());
        }
        context.extend_from_slice(&encoded_topology);

        for (index, stream) in sender.iter().enumerate() {
            context.push(index as u8);
            let material = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &[SECRET; 32]), &context);
            let expected: [u8; 16] = material.as_ref()[..16].try_into().unwrap();
            assert_eq!(*stream.key, expected);
            assert_eq!(*accepted_streams[index].0.key, expected);
            assert!(stream.track == accepted_streams[index].0.track);
            assert!(accepted_streams[index].1 == applications[index]);
            assert_eq!(
                stream
                    .key
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                expected_fixed[index]
            );
            context.pop();
        }
        assert!(accepted_topology == topo);
        assert_eq!(accepted_topology.displays(), displays.as_slice());
    }

    #[test]
    fn topology_key_changes_for_every_stream_on_any_topology_change() {
        use rubylight_native_api::workspace::{Display, Orientation};

        let base_tracks = tracks();
        let base_apps = applications();
        let base_displays = displays();
        let base_topo = Topology::new(&base_displays).unwrap();
        let base_encoded = base_topo.encode();
        let request = workspace_request();
        let digest = attachment_digest(OWNER).unwrap();
        let key = |tracks: &[Track], apps: &[Application], encoded: &[u8], index: usize| {
            *derive_key(
                TOPOLOGY_VERSION,
                &[SECRET; 32],
                ID,
                digest,
                GENERATION,
                request,
                tracks,
                apps,
                Some(encoded),
                index,
            )
        };
        let base: Vec<_> = (0..base_tracks.len())
            .map(|index| key(&base_tracks, &base_apps, &base_encoded, index))
            .collect();
        assert_ne!(base[0], base[1]);

        let (v1_sender, _) =
            issue_with(SECRET, ID, OWNER, GENERATION, request, &base_tracks).unwrap();
        let (v2_sender, _) = issue_workspace();
        let (v3_sender, v3_invitation) = issue_topology();
        let (accepted_streams, accepted_topo) = v3_invitation
            .accept_with_topology(OWNER, GENERATION, request)
            .unwrap();
        assert!(accepted_topo == base_topo);
        for index in 0..base_tracks.len() {
            assert_eq!(*v3_sender[index].key, base[index]);
            assert_eq!(*accepted_streams[index].0.key, base[index]);
            assert_ne!(*v1_sender[index].key, base[index]);
            assert_ne!(*v2_sender[index].key, base[index]);
        }

        let d0 = base_displays[0];
        let d1 = base_displays[1];
        let extra = Display {
            id: 3,
            x: 1440,
            y: 0,
            width: 1280,
            height: 720,
            scale_pct: 100,
            orientation: Orientation::Landscape,
            primary: false,
        };
        let variants = [
            ("id", vec![d0, Display { id: 3, ..d1 }]),
            ("x", vec![Display { x: -1921, ..d0 }, d1]),
            ("y", vec![Display { y: -119, ..d0 }, d1]),
            ("width", vec![Display { width: 1919, ..d0 }, d1]),
            ("height", vec![Display { height: 1079, ..d0 }, d1]),
            (
                "scale_pct",
                vec![
                    Display {
                        scale_pct: 150,
                        ..d0
                    },
                    d1,
                ],
            ),
            (
                "orientation_0",
                vec![
                    Display {
                        orientation: Orientation::LandscapeFlipped,
                        ..d0
                    },
                    d1,
                ],
            ),
            (
                "orientation_1",
                vec![
                    d0,
                    Display {
                        orientation: Orientation::PortraitFlipped,
                        ..d1
                    },
                ],
            ),
            (
                "primary",
                vec![
                    Display {
                        primary: true,
                        ..d0
                    },
                    Display {
                        primary: false,
                        ..d1
                    },
                ],
            ),
            (
                "second_scale",
                vec![
                    d0,
                    Display {
                        scale_pct: 200,
                        ..d1
                    },
                ],
            ),
            ("fewer_displays", vec![d1]),
            ("more_displays", vec![d0, d1, extra]),
        ];
        for (label, changed_displays) in variants {
            let changed_topo = Topology::new(&changed_displays).unwrap();
            assert!(changed_topo != base_topo, "{label}");
            let encoded = changed_topo.encode();
            for (index, original) in base.iter().enumerate() {
                assert_ne!(
                    *original,
                    key(&base_tracks, &base_apps, &encoded, index),
                    "{label} stream {index}"
                );
            }
        }

        let mut changed_apps = base_apps.clone();
        changed_apps[1].reopen = Some(0x44);
        let mut changed_tracks = base_tracks.clone();
        changed_tracks[1].incarnation += 1;
        for (index, original) in base.iter().enumerate() {
            assert_ne!(
                *original,
                key(&base_tracks, &changed_apps, &base_encoded, index)
            );
            assert_ne!(
                *original,
                key(&changed_tracks, &base_apps, &base_encoded, index)
            );
        }
    }

    #[test]
    fn topology_invitations_enforce_controller_only_and_reject_mismatches() {
        let valid_tracks = tracks();
        let valid_apps = applications();
        let topo = topology();
        let request = workspace_request();
        let mut duplicate_tracks = valid_tracks.clone();
        duplicate_tracks[1].window = duplicate_tracks[0].window;
        let zero_id_apps = [
            Application {
                id: 0,
                reopen: Some(1),
            },
            valid_apps[1],
        ];
        let duplicate_id_apps = [
            Application {
                id: 0x11,
                reopen: Some(1),
            },
            Application {
                id: 0x11,
                reopen: Some(2),
            },
        ];
        let zero_reopen_apps = [
            Application {
                id: 0x11,
                reopen: Some(0),
            },
            valid_apps[1],
        ];

        let fail = |secret, id, token, generation, req, tracks: &[Track], apps: &[Application]| {
            assert_eq!(
                error(issue_topology_with(
                    secret, id, token, generation, req, tracks, apps, &topo
                )),
                Error::Invalid
            );
        };
        let t = valid_tracks.as_slice();
        let a = valid_apps.as_slice();
        fail(0, ID, OWNER, GENERATION, request, t, a);
        fail(SECRET, [0; 16], OWNER, GENERATION, request, t, a);
        fail(SECRET, ID, "", GENERATION, request, t, a);
        fail(SECRET, ID, OWNER, 0, request, t, a);
        fail(
            SECRET,
            ID,
            OWNER,
            GENERATION,
            Request {
                viewer: true,
                ..request
            },
            t,
            a,
        );
        fail(SECRET, ID, OWNER, GENERATION, request, &[], &[]);
        fail(SECRET, ID, OWNER, GENERATION, request, &duplicate_tracks, a);
        fail(SECRET, ID, OWNER, GENERATION, request, t, &valid_apps[..1]);
        fail(SECRET, ID, OWNER, GENERATION, request, t, &zero_id_apps);
        fail(
            SECRET,
            ID,
            OWNER,
            GENERATION,
            request,
            t,
            &duplicate_id_apps,
        );
        fail(SECRET, ID, OWNER, GENERATION, request, t, &zero_reopen_apps);

        // Cross-version acceptance refusals; v1 and v2 stay unaffected.
        let (_, v1_inv) =
            issue_with(SECRET, ID, OWNER, GENERATION, request, &valid_tracks).unwrap();
        assert_eq!(
            error(v1_inv.accept_with_topology(OWNER, GENERATION, request)),
            Error::Invalid
        );
        let (_, v2_inv) = issue_workspace();
        assert_eq!(
            error(v2_inv.accept_with_topology(OWNER, GENERATION, request)),
            Error::Invalid
        );
        let (_, v3_for_v1) = issue_topology();
        assert_eq!(
            error(v3_for_v1.accept(OWNER, GENERATION, request)),
            Error::Invalid
        );
        let (_, v3_for_v2) = issue_topology();
        assert_eq!(
            error(v3_for_v2.accept_for_workspace(OWNER, GENERATION, request)),
            Error::Invalid
        );

        let (v1_sender, v1_ok) = issue();
        let v1_accepted = v1_ok.accept(OWNER, GENERATION, self::request()).unwrap();
        assert_eq!(*v1_sender[0].key, *v1_accepted[0].key);
        let (v2_sender, v2_ok) = issue_workspace();
        let v2_accepted = v2_ok
            .accept_for_workspace(OWNER, GENERATION, request)
            .unwrap();
        assert_eq!(*v2_sender[0].key, *v2_accepted[0].0.key);

        for (token, generation, changed) in [
            ("different", GENERATION, request),
            (OWNER, GENERATION + 1, request),
            (
                OWNER,
                GENERATION,
                Request {
                    challenge: [2; 16],
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    selection: SELECTION + 1,
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    presentation: PRESENTATION + 1,
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    revision: REVISION + 1,
                    ..request
                },
            ),
            (
                OWNER,
                GENERATION,
                Request {
                    viewer: true,
                    ..request
                },
            ),
        ] {
            assert_eq!(
                error(
                    issue_topology()
                        .1
                        .accept_with_topology(token, generation, changed)
                ),
                Error::Stale
            );
        }
        for token in ["", "not a token"] {
            assert_eq!(
                error(
                    issue_topology()
                        .1
                        .accept_with_topology(token, GENERATION, request)
                ),
                Error::Invalid
            );
        }
    }
}
