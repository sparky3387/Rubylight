//! Live Work session runtime binding an `AttachmentTicket`, TLS 1.3 ALPN
//! `rubylight-work/1` endpoint specification, `WindowController`,
//! [`MultiWindowManager`], `nightjar_core::work_*` channels, and
//! `nightjar_desktop_media::workstation` adapters.
//!
//! Enforces immediate frame clear, held-key release, and audio/clipboard
//! teardown on focus loss, `ReleaseInput` (`Ctrl+Alt+Shift+R`), disconnect,
//! handoff, connection loss, host end, or revocation.

use std::collections::BTreeMap;
use std::fs::File as FsFile;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::Arc;
use std::time::Instant;

use nightjar_core::http::native_api::workstation::{
    AttachmentTicket, FileEntrySummary, PreparedUpload, WORK_ALPN, WorkRole as WireRole,
    WorkstationCapabilities, rotated_switch_binding, valid_resume_binding,
};
use nightjar_core::http::{ClientIdentity, pem_decode_certificate};
use nightjar_core::video::{Frame, FrameType};
use nightjar_core::work_audio::{Block, Direction as AudioDirection, Error as AudioError};
use nightjar_core::work_clipboard::{
    Access as ClipboardAccess, Error as ClipboardError, FileEntry,
};
use nightjar_core::work_connection::{
    ActiveRoutes, Channels, Error as WireError, Event as ChannelEvent, Route, Service,
    WorkTlsConfig, connect as connect_work_channels,
};
use nightjar_core::work_files::{
    self, Direction as FileDirection, Pending as PendingFile, Transfer,
};
use nightjar_core::work_input::Error as InputError;
use nightjar_core::work_video::{
    self, Error as VideoError, Negotiation as VideoNegotiation, Picture, Track, Video,
};
use nightjar_core::work_webauthn::{CancelReason as WebAuthnCancelReason, Error as WebAuthnError};
use nightjar_desktop_config::strings::{en, trf};
use nightjar_desktop_media::workstation::{
    audio::{WorkAudioAdapter, WorkAudioSink, WorkMicSource},
    clipboard::{
        DesktopClipboardPayload, FileOfferState, PendingFileOffer, WorkClipboardAdapter,
        WorkClipboardBackend,
    },
    input::{
        TranslatedKey, TranslatedPen, WorkInputTranslator, is_release_input_chord,
        is_sdl_pen_proximity_out,
    },
    video::{
        DecodeOutcomeKind, NoopVideoSink, PresentedSurfaceFrame, WorkVideoAdapter, WorkVideoSink,
    },
};
use nightjar_desktop_ui::ui::work::{PresentationMode, TransferStatus, WorkFileTransfer};
#[cfg(test)]
use nightjar_policy::workstation::windows::SurfaceFrame;
use nightjar_policy::workstation::{
    AttachmentResponse, AttachmentResult, FrameStamp, InputId, LossReason, Phase, PresentationId,
    Role, Scope, WorkOffer,
    webauthn::CeremonyState,
    windows::{
        Error as WindowError, Incarnation, PointerAction, ReleaseReport, SurfaceKey,
        SurfaceSnapshot, WindowController, WindowId,
    },
};
use sdl3_sys::everything::{SDL_Event, SDL_Keymod, SDL_Scancode};

use crate::config::HostRecord;

use super::files::{
    ManagedFileTransfer, PendingFileNegotiation, StagingReservation, StreamingSha256,
    TransferOrigin, cleanup_verified_staging_handle, clipboard_download_file,
    clipboard_upload_file, create_private_staging_file, direct_download_file, direct_upload_file,
    remove_staging_file,
};
use super::present::WindowedWorkVideoSink;
#[cfg(test)]
use super::webauthn::WorkWebAuthnBackend;
use super::webauthn::{WebAuthnOutbound, WorkWebAuthnBridge, platform_webauthn_backend};
use super::windows::{
    MultiWindowManager, NativeWindowBackend, NativeWindowId, ReconcileReport, SdlWindowBackend,
};

/// Maximum automatic retries for transient `work_video` negotiation failures (`Denied`/`Conflict`/`Unavailable`)
/// before surfacing an explicit terminal video negotiation error without starving other channels (B1).
const MAX_VIDEO_NEGOTIATION_RETRIES: u8 = 2;

/// Bounded queue of authenticated stream ids whose RWFC cancellation could
/// not yet be delivered on the current connection. Survives detach/reattach
/// for the same controller owner and is flushed before new file activity.
const MAX_PENDING_FILE_CANCELS: usize = 64;

/// Validated TLS 1.3 ALPN `rubylight-work/1` endpoint specification bound to one
/// [`AttachmentTicket`] and paired host/client certificates.
///
/// Resumption and 0-RTT early data are always disabled; `Debug` redacts all
/// secret key and attachment token material.
#[derive(Clone)]
pub struct WorkTlsEndpoint {
    pub host_address: String,
    pub work_port: u16,
    pub alpn: String,
    pub generation: u64,
    pub role: Role,
    pub scope_label: String,
    pub tls_1_3_only: bool,
    pub resumption_disabled: bool,
    pub early_data_disabled: bool,
    pinned_host_cert_der: Vec<u8>,
    pinned_host_cert_sha256: [u8; 32],
    client_cert_der: Vec<u8>,
    client_key_pkcs8: Vec<u8>,
    attachment_token: String,
}

impl Drop for WorkTlsEndpoint {
    fn drop(&mut self) {
        nightjar_desktop_media::workstation::volatile_zero_bytes_vec_full(
            &mut self.client_key_pkcs8,
        );
        nightjar_desktop_media::workstation::volatile_zero_string(&mut self.attachment_token);
    }
}

impl std::fmt::Debug for WorkTlsEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkTlsEndpoint")
            .field("host_address", &self.host_address)
            .field("work_port", &self.work_port)
            .field("alpn", &self.alpn)
            .field("generation", &self.generation)
            .field("role", &self.role)
            .field("tls_1_3_only", &self.tls_1_3_only)
            .field("resumption_disabled", &self.resumption_disabled)
            .field("early_data_disabled", &self.early_data_disabled)
            .finish_non_exhaustive()
    }
}

impl WorkTlsEndpoint {
    /// Validates `ticket`, decodes the paired host leaf certificate DER, and binds
    /// the client certificate/key from `identity` for TLS 1.3 ALPN `rubylight-work/1`.
    pub fn prepare(
        ticket: &AttachmentTicket,
        record: &HostRecord,
        identity: &ClientIdentity,
    ) -> Result<Self, String> {
        if ticket.work_alpn != WORK_ALPN {
            return Err(trf(
                "Unsupported Work ALPN ({0}); expected {1}.",
                &[&ticket.work_alpn, &WORK_ALPN],
            ));
        }
        if ticket.work_port == 0 {
            return Err(en("Attachment ticket named port 0.").to_owned());
        }
        if ticket.generation == 0 {
            return Err(en("Attachment ticket named generation 0.").to_owned());
        }
        if ticket.attachment_token.is_empty()
            || ticket.attachment_token.len() > 128
            || !ticket
                .attachment_token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(en("Attachment ticket carried an invalid attachment token.").to_owned());
        }
        let role = match ticket.role {
            WireRole::Control => Role::Control,
            WireRole::Viewer => Role::Viewer,
            WireRole::Unknown => {
                return Err(en("Attachment ticket carried an unknown Work role.").to_owned());
            }
        };
        let host_pem = record.server_certificate.as_deref().ok_or_else(|| {
            en("This PC is not paired with a pinned host certificate.").to_owned()
        })?;
        let pinned_host_cert_der = pem_decode_certificate(host_pem)
            .map_err(|e| trf("Invalid host certificate: {}", &[&e.to_string()]))?;
        if pinned_host_cert_der.is_empty() {
            return Err(en("Pinned host certificate is empty.").to_owned());
        }
        if record.address.trim().is_empty() {
            return Err(en("Paired PC has no address for Work TLS transport.").to_owned());
        }
        let pinned_host_cert_sha256 = fingerprint(&pinned_host_cert_der);
        Ok(Self {
            host_address: record.address.clone(),
            work_port: ticket.work_port,
            alpn: ticket.work_alpn.clone(),
            generation: ticket.generation,
            role,
            scope_label: ticket.scope.clone(),
            tls_1_3_only: true,
            resumption_disabled: true,
            early_data_disabled: true,
            pinned_host_cert_der,
            pinned_host_cert_sha256,
            client_cert_der: identity.certificate_der().to_vec(),
            client_key_pkcs8: identity.private_key_pkcs8().to_vec(),
            attachment_token: ticket.attachment_token.clone(),
        })
    }

    pub fn pinned_host_cert_sha256(&self) -> [u8; 32] {
        self.pinned_host_cert_sha256
    }

    /// Builds a [`WorkTlsConfig`] ready to dial this endpoint over mutual-TLS 1.3
    /// with ALPN `rubylight-work/1`.
    pub fn to_tls_config(&self, identity: &ClientIdentity) -> WorkTlsConfig {
        WorkTlsConfig::new(
            self.host_address.clone(),
            self.work_port,
            self.pinned_host_cert_der.clone(),
            identity.clone(),
            self.attachment_token.clone(),
            self.generation,
            self.role,
        )
    }
}

/// Reason a local safety/privacy teardown ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeardownReason {
    FocusLoss,
    ReleaseInput,
    Disconnect,
    Handoff,
    ConnectionLost,
    HostEnded,
    Revoked(LossReason),
}

/// Audit summary returned whenever safety/privacy teardown executes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeardownReport {
    pub reason: TeardownReason,
    pub release: ReleaseReport,
    pub frames_cleared: bool,
    pub audio_torn_down: bool,
    pub clipboard_torn_down: bool,
    pub windows_destroyed: bool,
}

/// Desired vs confirmed Work channel state (H2) so negotiations serialize cleanly
/// (one `RWBN` in flight at a time) and automatically reconcile after presentation
/// receipts, replies, focus switches, and soft teardown.
#[derive(Clone, Debug, Default)]
struct DesiredChannels {
    video: bool,
    playback: bool,
    microphone: bool,
    clipboard: Option<(ClipboardAccess, bool)>,
    input: Option<SurfaceKey>,
    webauthn: bool,
}

struct PendingVideoNegotiation {
    revision: u64,
    request_gen: u64,
    negotiation: VideoNegotiation,
}

/// Verified committed download handle handed off from the SDL main thread to
/// `WorkFilesWorker` for non-blocking, handle-preserving atomic publication (B4 + M3).
pub struct PendingDownloadPublish {
    pub transfer_id: u64,
    pub handle: FsFile,
    pub staging_path: PathBuf,
    pub staging_reservation: Option<StagingReservation>,
    pub expected_sha256: [u8; 32],
    pub expected_size: u64,
    pub display_name: String,
    pub dest_dir: Option<PathBuf>,
    #[cfg(test)]
    pub force_cross_fs: bool,
    #[cfg(test)]
    pub on_chunk: Option<Box<dyn FnMut(u64) + Send>>,
}

/// Bridge ensuring `work_video::Video::present` records a `WindowController`
/// presentation receipt ONLY after `WindowedWorkVideoSink` actually decodes and
/// renders onto `MultiWindowManager` (B1).
struct NativePresentBridge<'a, B: NativeWindowBackend, S: WindowedWorkVideoSink> {
    sink: &'a mut S,
    windows: &'a mut MultiWindowManager<B>,
}

struct PendingDecodeTicket {
    picture: Picture,
    surface: SurfaceKey,
    revision: u64,
    frame_number: u32,
    frame_type: FrameType,
}

impl<B: NativeWindowBackend, S: WindowedWorkVideoSink> WorkVideoSink
    for NativePresentBridge<'_, B, S>
{
    fn present_frame(&mut self, surface: SurfaceKey, track: Track, frame: &Frame) -> bool {
        self.sink
            .present_frame_to_windows(surface, track, frame, self.windows)
    }

    fn retains_encoded_payload(&self) -> bool {
        self.sink.retains_encoded_payload()
    }

    fn clear_surface(&mut self, surface: SurfaceKey) {
        self.sink.clear_surface(surface);
        self.windows.clear_surface_frame(surface);
    }

    fn clear_all(&mut self) {
        self.sink.clear_all();
        self.windows.clear_all_frames();
    }
}

/// Only local ownership history and paused file handles survive disconnect.
/// A new ticket, transport and grants are required on reattach; the local
/// presentation identity stays stable across verified presentation switches.
pub struct DetachedWorkSession {
    pub host_id: u64,
    pub host_unique_id: String,
    pub pinned_host_cert_sha256: [u8; 32],
    client_cert_sha256: [u8; 32],
    retired_token_sha256: [u8; 32],
    resume_binding: Option<String>,
    scope: String,
    presentation: PresentationId,
    pub generation: u64,
    pub role: Role,
    pub controller: WindowController,
    pub transfers: BTreeMap<u64, ManagedFileTransfer>,
    pub next_transfer_id: u64,
    pending_file_cancels: Vec<[u8; 16]>,
    pending_file_cancels_overflowed: bool,
}

fn fingerprint(bytes: &[u8]) -> [u8; 32] {
    let mut hash = StreamingSha256::new();
    hash.update(bytes);
    hash.finalize()
}

impl DetachedWorkSession {
    /// The last device leaving advances the public generation exactly once.
    /// A controller readmitted while another viewer stayed keeps its generation.
    pub(super) fn permits_generation(&self, generation: u64) -> bool {
        generation != 0
            && (generation == self.generation || self.generation.checked_add(1) == Some(generation))
    }

    pub(super) fn same_pairing(
        &self,
        host_id: u64,
        record: &HostRecord,
        identity: &ClientIdentity,
    ) -> bool {
        self.host_id == host_id
            && !self.host_unique_id.is_empty()
            && self.host_unique_id == record.unique_id
            && self.client_cert_sha256 == fingerprint(identity.certificate_der())
            && record
                .server_certificate
                .as_deref()
                .and_then(|cert| pem_decode_certificate(cert).ok())
                .is_some_and(|cert| fingerprint(&cert) == self.pinned_host_cert_sha256)
    }

    pub(super) fn matches_owner(&self, ticket: &AttachmentTicket) -> bool {
        self.role == Role::Control
            && ticket.role == WireRole::Control
            && self.scope == ticket.scope
            && self.controller.session().phase() == Phase::Detached
            && self.permits_generation(ticket.generation)
            && match (&self.resume_binding, &ticket.resume_binding) {
                (Some(previous), Some(current)) => {
                    valid_resume_binding(previous)
                        && valid_resume_binding(current)
                        && previous == current
                }
                // Older hosts offer no proof across a generation boundary.
                (None, None) => self.generation == ticket.generation,
                _ => false,
            }
    }

    pub(super) fn retired_token(&self, ticket: &AttachmentTicket) -> bool {
        self.retired_token_sha256 == fingerprint(ticket.attachment_token.as_bytes())
    }

    pub(super) fn retain_granted_files(
        &mut self,
        grants: &nightjar_core::http::native_api::workstation::CallerStatus,
    ) {
        self.transfers.retain(|_, t| match t.origin {
            TransferOrigin::DirectDownload => grants.files_read,
            TransferOrigin::DirectUpload => grants.files_write,
            TransferOrigin::ClipboardDownload => grants.files_read && grants.clipboard_read,
            TransferOrigin::ClipboardUpload => grants.files_write && grants.clipboard_write,
        });
    }

    /// Cancels a paused/resumable transfer while detached, retaining its exact
    /// stream id so reconnect can retire the host paused job with RWFC before
    /// any new file activity starts.
    pub fn cancel_file_transfer(&mut self, transfer_id: u64) -> bool {
        let Some(managed) = self.transfers.get_mut(&transfer_id) else {
            return false;
        };
        if managed.status == TransferStatus::Cancelled {
            return false;
        }
        if let Some(stream) = managed
            .stream_id
            .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream))
            && !self.pending_file_cancels.contains(&stream)
        {
            if self.pending_file_cancels.len() >= MAX_PENDING_FILE_CANCELS {
                self.pending_file_cancels_overflowed = true;
            } else {
                self.pending_file_cancels.push(stream);
            }
        }
        managed.cancel();
        true
    }
}

/// Magic prefix for host-to-Nightjar `RWVD` video datagram records carried on the
/// authenticated `rubylight-work/1` mTLS 1.3 stream (`ChannelEvent::Other`).
pub const RWVD_MAGIC: &[u8; 4] = b"RWVD";
/// Exact byte length of the `RWVD` video datagram header.
pub const RWVD_HEADER_LEN: usize = 32;
/// Wire version for `RWVD` video datagram records.
pub const RWVD_VERSION: u8 = 1;

/// Validated 32-byte `RWVD` video datagram header + sealed `RWVS` payload slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedRwvdRecord<'a> {
    pub generation: u64,
    pub window: u64,
    pub incarnation: u64,
    pub payload: &'a [u8],
}

/// Validates and parses a host-to-Nightjar `RWVD` video datagram record:
/// - `0..4`: `b"RWVD"`
/// - `4`: `1u8` (version)
/// - `5..8`: `[0u8; 3]` (reserved zeroes)
/// - `8..16`: `generation` (`u64` LE; nonzero and equal to `expected_generation`)
/// - `16..24`: `window` (`u64` LE; nonzero)
/// - `24..32`: `incarnation` (`u64` LE; nonzero)
/// - `32..`: non-empty sealed AES-GCM `RWVS`-keyed video datagram
pub fn parse_rwvd_record<'a>(
    bytes: &'a [u8],
    expected_generation: u64,
) -> Option<ParsedRwvdRecord<'a>> {
    if expected_generation == 0 || bytes.len() <= RWVD_HEADER_LEN {
        return None;
    }
    if &bytes[0..4] != RWVD_MAGIC || bytes[4] != RWVD_VERSION || bytes[5..8] != [0u8; 3] {
        return None;
    }
    let generation = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let window = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    let incarnation = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    if generation == 0 || generation != expected_generation || window == 0 || incarnation == 0 {
        return None;
    }
    Some(ParsedRwvdRecord {
        generation,
        window,
        incarnation,
        payload: &bytes[RWVD_HEADER_LEN..],
    })
}

/// Live workstation session runtime bound to one exact [`AttachmentTicket`].
pub struct WorkSessionRuntime<B: NativeWindowBackend = SdlWindowBackend> {
    host_id: u64,
    host_unique_id: String,
    ticket: AttachmentTicket,
    endpoint: WorkTlsEndpoint,
    controller: WindowController,
    windows: MultiWindowManager<B>,
    channels: Option<Channels>,
    routes: ActiveRoutes,
    desired: DesiredChannels,
    soft_suspended: bool,
    /// H2: Set when video packets/frames were dropped while `soft_suspended`, so refocus
    /// triggers a fresh keyframe / video renegotiation cleanly.
    video_keyframe_needed_on_resume: bool,
    has_presented_frame: bool,
    confirmed_clipboard_access: Option<ClipboardAccess>,
    pending_clipboard_bind: Option<(ClipboardAccess, bool)>,
    last_observed_local_clipboard_seq: u64,
    local_outbound_sync_pending: bool,
    /// Whether automatic OS clipboard text/image sync is locally enabled in each direction.
    /// Explicit clipboard-file uploads still negotiate the clipboard route while these stay
    /// false, without reading or publishing the OS clipboard.
    os_clipboard_sync_read: bool,
    os_clipboard_sync_write: bool,
    /// Live directional clipboard grants supplied by `sync_clipboard_grant` for this
    /// attachment. Kept separate from negotiated `media_clipboard.access()` (which focus
    /// loss and route teardown wipe) so `sync_file_grants` never cancels preserved clipboard
    /// transfers before the new attachment's clipboard grant state has arrived.
    clipboard_grants: Option<ClipboardAccess>,
    pending_service_bind: Option<Service>,
    pending_input_surface: Option<SurfaceKey>,
    /// Surface whose input bind was refused or whose host input route was
    /// stopped. Reconcile must not automatically retry it on every presented
    /// frame; an explicit focus or pointer gesture clears this fence.
    input_blocked_surface: Option<SurfaceKey>,
    pending_video: Option<PendingVideoNegotiation>,
    video: Option<Video>,
    video_revision: u64,
    video_request_gen: u64,
    video_retry_attempts: u8,
    video_terminal_error: Option<VideoError>,
    pending_video_error_notice: Option<&'static str>,
    video_workspace: bool,
    has_host_video_tracks: bool,
    authenticated_window_apps: BTreeMap<SurfaceKey, u64>,
    authenticated_apps_video_revision: Option<u64>,
    authenticated_apps_track_count: usize,
    next_decode_job_id: u64,
    pending_decode_pictures: BTreeMap<u64, PendingDecodeTicket>,
    transfers: BTreeMap<u64, Transfer>,
    next_transfer_id: u64,
    pending_file: Option<PendingFileNegotiation>,
    active_transfer_id: Option<u64>,
    pending_file_cancels: Vec<[u8; 16]>,
    pending_file_cancels_overflowed: bool,
    needs_transport_reset: bool,
    transport_failed: bool,
    pending_download_publishes: Vec<PendingDownloadPublish>,
    file_transfers: BTreeMap<u64, ManagedFileTransfer>,
    capabilities: WorkstationCapabilities,
    mic_granted: bool,
    tablet_granted: bool,
    files_read_granted: bool,
    files_write_granted: bool,
    media_video: WorkVideoAdapter,
    media_audio: WorkAudioAdapter,
    media_clipboard: WorkClipboardAdapter,
    media_input: WorkInputTranslator,
    webauthn: WorkWebAuthnBridge,
    webauthn_granted: bool,
    webauthn_capability: bool,
    stamp: FrameStamp,
    started_at: Instant,
    active: bool,
    #[cfg(test)]
    drop_trace: Option<Arc<std::sync::Mutex<Vec<&'static str>>>>,
}

impl<B: NativeWindowBackend> WorkSessionRuntime<B> {
    fn attach_local_controller(
        controller: &mut WindowController,
        scope: Scope,
        generation: u64,
        is_reattach: bool,
    ) -> Result<FrameStamp, String> {
        let begin = controller.begin_attach(scope).map_err(|refusal| {
            let reason = format!("{refusal:?}");
            if is_reattach {
                trf("Work session reattach refused locally: {}", &[&reason])
            } else {
                trf("Work session attach refused locally: {}", &[&reason])
            }
        })?;
        let accepted = controller
            .receive_attachment(AttachmentResponse {
                request: begin.request.request,
                selection_revision: begin.request.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation,
                    isolation_verified: true,
                    scope,
                },
            })
            .map_err(|refusal| {
                let reason = format!("{refusal:?}");
                if is_reattach {
                    trf("Work reattachment rejected locally: {}", &[&reason])
                } else {
                    trf("Work attachment rejected locally: {}", &[&reason])
                }
            })?;
        Ok(FrameStamp {
            generation: accepted.generation,
            selection_revision: accepted.selection_revision,
            presentation: accepted.scope.presentation,
        })
    }

    fn build_from_controller(
        host_id: u64,
        ticket: AttachmentTicket,
        record: &HostRecord,
        endpoint: WorkTlsEndpoint,
        controller: WindowController,
        backend: B,
        stamp: FrameStamp,
    ) -> Self {
        let initial_presentation = super::projection::presentation_mode_from_scope(&ticket.scope);
        Self {
            host_id,
            host_unique_id: record.unique_id.clone(),
            ticket,
            endpoint,
            controller,
            windows: MultiWindowManager::with_presentation(backend, initial_presentation),
            channels: None,
            routes: ActiveRoutes::default(),
            desired: DesiredChannels::default(),
            soft_suspended: false,
            video_keyframe_needed_on_resume: false,
            has_presented_frame: false,
            confirmed_clipboard_access: None,
            pending_clipboard_bind: None,
            last_observed_local_clipboard_seq: 0,
            local_outbound_sync_pending: false,
            os_clipboard_sync_read: true,
            os_clipboard_sync_write: true,
            clipboard_grants: None,
            pending_service_bind: None,
            pending_input_surface: None,
            input_blocked_surface: None,
            pending_video: None,
            video: None,
            video_revision: 0,
            video_request_gen: 0,
            video_retry_attempts: 0,
            video_terminal_error: None,
            pending_video_error_notice: None,
            video_workspace: false,
            has_host_video_tracks: false,
            authenticated_window_apps: BTreeMap::new(),
            authenticated_apps_video_revision: None,
            authenticated_apps_track_count: 0,
            next_decode_job_id: 1,
            pending_decode_pictures: BTreeMap::new(),
            transfers: BTreeMap::new(),
            next_transfer_id: 1,
            pending_file: None,
            active_transfer_id: None,
            pending_file_cancels: Vec::new(),
            pending_file_cancels_overflowed: false,
            needs_transport_reset: false,
            transport_failed: false,
            pending_download_publishes: Vec::new(),
            file_transfers: BTreeMap::new(),
            capabilities: WorkstationCapabilities::default(),
            mic_granted: false,
            tablet_granted: false,
            files_read_granted: false,
            files_write_granted: false,
            media_video: WorkVideoAdapter::new(),
            media_audio: WorkAudioAdapter::new(),
            media_clipboard: WorkClipboardAdapter::new(),
            media_input: WorkInputTranslator::new(),
            webauthn: WorkWebAuthnBridge::new(record.name.clone(), platform_webauthn_backend()),
            webauthn_granted: false,
            webauthn_capability: false,
            stamp,
            started_at: Instant::now(),
            active: true,
            #[cfg(test)]
            drop_trace: None,
        }
    }

    /// Opens a live Work session runtime bound to `ticket`, validating the TLS 1.3
    /// ALPN `rubylight-work/1` endpoint and pinning the [`WindowController`] to the
    /// exact host-issued generation and role.
    pub fn open_from_ticket(
        host_id: u64,
        ticket: AttachmentTicket,
        record: &HostRecord,
        identity: &ClientIdentity,
        backend: B,
    ) -> Result<Self, String> {
        let endpoint = WorkTlsEndpoint::prepare(&ticket, record, identity)?;
        let presentation_raw = parse_presentation_id(&ticket.scope);
        let scope = Scope {
            presentation: PresentationId::new(presentation_raw),
            role: endpoint.role,
        };
        let mut controller = WindowController::new();
        controller.negotiate(WorkOffer::Compatible);
        let stamp =
            Self::attach_local_controller(&mut controller, scope, ticket.generation, false)?;
        Ok(Self::build_from_controller(
            host_id, ticket, record, endpoint, controller, backend, stamp,
        ))
    }

    /// Called only for a ticket correlated with the latest authorized status.
    /// Report whether local state survived so queued work cannot cross a new pairing.
    pub fn reattach_from_ticket(
        host_id: u64,
        mut detached: DetachedWorkSession,
        ticket: AttachmentTicket,
        record: &HostRecord,
        identity: &ClientIdentity,
        backend: B,
    ) -> Result<(Self, bool), String> {
        let endpoint = WorkTlsEndpoint::prepare(&ticket, record, identity)?;
        if detached.retired_token(&ticket) {
            return Err(
                en("The previous workstation connection expired. Reconnect to continue.")
                    .to_owned(),
            );
        }
        if !detached.same_pairing(host_id, record, identity) || !detached.matches_owner(&ticket) {
            for transfer in detached.transfers.values_mut() {
                transfer.cancel();
            }
            drop(detached);
            return Self::connect_from_ticket(host_id, ticket, record, identity, backend)
                .map(|runtime| (runtime, false));
        }
        let scope = Scope {
            presentation: detached.presentation,
            role: endpoint.role,
        };
        let stamp = Self::attach_local_controller(
            &mut detached.controller,
            scope,
            ticket.generation,
            true,
        )?;
        // Retain only eligible resumable transfers carrying a live `Transfer` handle.
        detached.transfers.retain(|_, t| t.transfer.is_some());
        let mut runtime = Self::build_from_controller(
            detached.host_id,
            ticket,
            record,
            endpoint,
            detached.controller,
            backend,
            stamp,
        );
        runtime.next_transfer_id = detached.next_transfer_id.max(1);
        runtime.pending_file_cancels = detached.pending_file_cancels;
        runtime.pending_file_cancels_overflowed = detached.pending_file_cancels_overflowed;
        runtime.file_transfers = detached.transfers;
        if let Err(err) = runtime.dial_and_attach(identity) {
            runtime.shutdown_now();
            return Err(err);
        }
        Ok((runtime, true))
    }

    /// Consumes a disconnected/connection-lost controller runtime and extracts its
    /// preserved [`WindowController`] + ONLY eligible paused resumable file transfers
    /// keyed to verified pairing and ownership continuity (B3).
    pub fn into_detached_session(mut self) -> Option<DetachedWorkSession> {
        if self.active
            || self.endpoint.role != Role::Control
            || self.controller.session().phase() != Phase::Detached
        {
            return None;
        }
        let mut transfers = std::mem::take(&mut self.file_transfers);
        // Drop completed, failed, or cancelled transfers so stale filenames never leak.
        transfers.retain(|_, t| t.transfer.is_some() && t.requires_fresh_consent);
        let controller = std::mem::replace(&mut self.controller, WindowController::new());
        Some(DetachedWorkSession {
            host_id: self.host_id,
            host_unique_id: self.host_unique_id.clone(),
            pinned_host_cert_sha256: self.endpoint.pinned_host_cert_sha256(),
            client_cert_sha256: fingerprint(&self.endpoint.client_cert_der),
            retired_token_sha256: fingerprint(self.ticket.attachment_token.as_bytes()),
            resume_binding: self.ticket.resume_binding.clone(),
            scope: self.ticket.scope.clone(),
            presentation: self.stamp.presentation,
            generation: self.stamp.generation,
            role: self.endpoint.role,
            controller,
            transfers,
            next_transfer_id: self.next_transfer_id,
            pending_file_cancels: std::mem::take(&mut self.pending_file_cancels),
            pending_file_cancels_overflowed: self.pending_file_cancels_overflowed,
        })
    }

    /// Opens a Work session runtime from `ticket` and immediately dials the
    /// paired host's mutual-TLS 1.3 ALPN `rubylight-work/1` endpoint, attaching
    /// the live [`Channels`] and starting authenticated `work_video` negotiation.
    /// On dial failure, tears down locally and returns a truthful error without
    /// falling back to GameStream.
    pub fn connect_from_ticket(
        host_id: u64,
        ticket: AttachmentTicket,
        record: &HostRecord,
        identity: &ClientIdentity,
        backend: B,
    ) -> Result<Self, String> {
        let mut runtime = Self::open_from_ticket(host_id, ticket, record, identity, backend)?;
        if let Err(err) = runtime.dial_and_attach(identity) {
            runtime.shutdown_now();
            return Err(err);
        }
        Ok(runtime)
    }

    /// Dials the validated mutual-TLS 1.3 ALPN `rubylight-work/1` endpoint,
    /// attaches the resulting [`Channels`], and initiates real `work_video`
    /// negotiation (`RWBN` kind 5/6) so authenticated tracks and `RWVD` decryptors
    /// come live immediately (B1).
    pub fn dial_and_attach(&mut self, identity: &ClientIdentity) -> Result<(), String> {
        let config = self.endpoint.to_tls_config(identity);
        let channels = connect_work_channels(&config, &self.controller, self.stamp)
            .map_err(|err| trf("Work TLS 1.3 connection failed: {}", &[&err.to_string()]))?;
        self.attach_channels(channels);
        self.video_request_gen = self.video_request_gen.saturating_add(1).max(1);
        self.video_retry_attempts = 0;
        self.video_terminal_error = None;
        self.pending_video_error_notice = None;
        self.desired.video = true;
        self.begin_video_negotiation()
            .map_err(|err| trf("Work video negotiation failed: {}", &[&format!("{err:?}")]))?;
        Ok(())
    }

    pub fn host_id(&self) -> u64 {
        self.host_id
    }

    #[cfg(test)]
    pub fn ticket(&self) -> &AttachmentTicket {
        &self.ticket
    }

    #[cfg(test)]
    pub fn endpoint(&self) -> &WorkTlsEndpoint {
        &self.endpoint
    }

    pub fn stamp(&self) -> FrameStamp {
        self.stamp
    }

    pub fn phase(&self) -> Phase {
        self.controller.session().phase()
    }

    pub fn is_active(&self) -> bool {
        self.active && self.phase() == Phase::Attached
    }

    #[cfg(test)]
    pub fn has_live_channels(&self) -> bool {
        self.channels.is_some()
    }

    pub fn controller(&self) -> &WindowController {
        &self.controller
    }

    #[cfg(test)]
    pub fn controller_mut(&mut self) -> &mut WindowController {
        &mut self.controller
    }

    pub fn windows(&self) -> &MultiWindowManager<B> {
        &self.windows
    }

    pub fn windows_mut(&mut self) -> &mut MultiWindowManager<B> {
        &mut self.windows
    }

    #[cfg(test)]
    pub fn media_video(&self) -> &WorkVideoAdapter {
        &self.media_video
    }

    #[cfg(test)]
    pub fn media_video_mut(&mut self) -> &mut WorkVideoAdapter {
        &mut self.media_video
    }

    #[cfg(test)]
    pub fn media_audio(&self) -> &WorkAudioAdapter {
        &self.media_audio
    }

    #[cfg(test)]
    pub fn media_audio_mut(&mut self) -> &mut WorkAudioAdapter {
        &mut self.media_audio
    }

    pub fn media_clipboard(&self) -> &WorkClipboardAdapter {
        &self.media_clipboard
    }

    pub fn media_clipboard_mut(&mut self) -> &mut WorkClipboardAdapter {
        &mut self.media_clipboard
    }

    pub fn media_input(&self) -> &WorkInputTranslator {
        &self.media_input
    }

    pub fn media_input_mut(&mut self) -> &mut WorkInputTranslator {
        &mut self.media_input
    }

    pub fn webauthn_state(&self) -> &CeremonyState {
        self.webauthn.state()
    }

    pub fn has_webauthn_route(&self) -> bool {
        self.routes.webauthn.is_some()
    }

    #[cfg(test)]
    pub fn has_input_route(&self) -> bool {
        self.routes.input.is_some()
    }

    #[cfg(test)]
    pub fn input_surface(&self) -> Option<SurfaceKey> {
        self.routes.input_surface
    }

    #[cfg(test)]
    pub fn has_microphone_route(&self) -> bool {
        self.routes.microphone.is_some()
    }

    #[cfg(test)]
    pub fn has_video_receiver(&self) -> bool {
        self.video.is_some()
    }

    pub fn has_host_video_tracks(&self) -> bool {
        self.has_host_video_tracks
    }

    pub fn has_authenticated_app_tracks(&self) -> bool {
        !self.authenticated_window_apps.is_empty()
    }

    #[cfg(test)]
    pub fn video_retry_attempts(&self) -> u8 {
        self.video_retry_attempts
    }

    #[cfg(test)]
    pub(crate) fn video_request_gen(&self) -> u64 {
        self.video_request_gen
    }

    #[cfg(test)]
    pub(crate) fn set_drop_trace_for_test(
        &mut self,
        trace: Arc<std::sync::Mutex<Vec<&'static str>>>,
    ) {
        self.drop_trace = Some(trace);
    }

    #[cfg(test)]
    pub fn pending_video_negotiation(&self) -> bool {
        self.pending_video.is_some()
    }

    #[cfg(test)]
    pub fn desired_video(&self) -> bool {
        self.desired.video
    }

    #[cfg(test)]
    pub fn video_negotiation_error(&self) -> Option<VideoError> {
        self.video_terminal_error
    }

    pub fn take_video_negotiation_notice(&mut self) -> Option<&'static str> {
        self.pending_video_error_notice.take()
    }

    #[cfg(test)]
    pub fn is_soft_suspended(&self) -> bool {
        self.soft_suspended
    }

    pub fn has_presented_frame(&self) -> bool {
        self.has_presented_frame
    }

    #[cfg(test)]
    pub fn confirmed_clipboard_access(&self) -> Option<ClipboardAccess> {
        self.confirmed_clipboard_access
    }

    pub fn authenticated_app_for_surface(&self, surface: SurfaceKey) -> Option<u64> {
        self.authenticated_window_apps.get(&surface).copied()
    }

    pub fn has_active_file_transfer(&self) -> bool {
        self.active_transfer_id.is_some() || self.pending_file.is_some()
    }

    pub fn needs_transport_reset(&self) -> bool {
        self.needs_transport_reset || self.pending_file_cancels_overflowed
    }

    #[cfg(test)]
    pub fn has_transport_failed(&self) -> bool {
        self.transport_failed
    }

    /// Drains verified download handles ready for off-thread atomic publication on `WorkFilesWorker` (B4 + M3).
    pub fn take_pending_download_publishes(&mut self) -> Vec<PendingDownloadPublish> {
        std::mem::take(&mut self.pending_download_publishes)
    }

    #[cfg(test)]
    pub(crate) fn stage_pending_download_publish_for_test(
        &mut self,
        publish: PendingDownloadPublish,
    ) {
        self.file_transfers.insert(
            publish.transfer_id,
            ManagedFileTransfer {
                transfer_id: publish.transfer_id,
                display_name: publish.display_name.clone(),
                origin: TransferOrigin::DirectDownload,
                wire_file: work_files::File {
                    direction: FileDirection::Download,
                    share: 1,
                    source: 1,
                    version: 1,
                    destination: 1,
                    size: publish.expected_size,
                    sha256: publish.expected_sha256,
                },
                transfer: None,
                stream_id: None,
                staging_path: None,
                staging_reservation: None,
                download_dest_dir: None,
                status: TransferStatus::VerifyingIntegrity,
                bytes_done: publish.expected_size,
                bytes_total: publish.expected_size,
                awaiting_ack: false,
                awaiting_commit: false,
                publishing_in_background: true,
                pending_download_ack: None,
                user_paused: false,
                requires_fresh_consent: false,
                integrity_verified: false,
                detail: None,
            },
        );
        self.pending_download_publishes.push(publish);
    }

    /// Synchronizes live `files_read` / `files_write` grants for resumable transfer checks (B3).
    pub fn sync_file_grants(&mut self, files_read: bool, files_write: bool) {
        self.files_read_granted = self.endpoint.role == Role::Control && files_read;
        self.files_write_granted = self.endpoint.role == Role::Control && files_write;
        self.cancel_grant_revoked_transfers(
            self.files_read_granted,
            self.files_write_granted,
            self.clipboard_grants,
        );
    }

    /// Immediately cancels any active or pending file transfer whose live grant was withdrawn
    /// so revoked uploads/downloads never linger in an in-progress state. Clipboard-transfer
    /// checks wait until the attachment's live clipboard grants have been synchronized.
    fn cancel_grant_revoked_transfers(
        &mut self,
        files_read: bool,
        files_write: bool,
        clipboard: Option<ClipboardAccess>,
    ) {
        let revoked: Vec<(u64, &'static str)> = self
            .file_transfers
            .iter()
            .filter_map(|(id, managed)| {
                let clipboard_allowed = |check: fn(&ClipboardAccess) -> bool| match clipboard {
                    Some(access) => check(&access),
                    None => true,
                };
                let allowed = match managed.origin {
                    TransferOrigin::DirectDownload => files_read,
                    TransferOrigin::DirectUpload => files_write,
                    TransferOrigin::ClipboardDownload => {
                        files_read
                            && clipboard_allowed(|access| access.read && access.files_read)
                    }
                    TransferOrigin::ClipboardUpload => {
                        files_write
                            && clipboard_allowed(|access| access.write && access.files_write)
                    }
                };
                (!allowed).then_some((*id, match managed.origin {
                    TransferOrigin::DirectDownload => "Download stopped because the Files read grant was revoked.",
                    TransferOrigin::DirectUpload => "Upload stopped because the Files write grant was revoked.",
                    TransferOrigin::ClipboardDownload => "Clipboard download stopped because the Clipboard read or Files read grant was revoked.",
                    TransferOrigin::ClipboardUpload => "Clipboard upload stopped because the Clipboard write or Files write grant was revoked.",
                }))
            })
            .collect();
        for (id, detail) in revoked {
            if self.cancel_file_transfer(id)
                && let Some(managed) = self.file_transfers.get_mut(&id)
            {
                managed.detail = Some(en(detail).to_owned());
            }
        }
    }

    /// True only when this controller attachment currently holds a bound clipboard route that
    /// negotiated both Clipboard write and Files write, with live host grants.
    pub fn clipboard_file_upload_ready(&self) -> bool {
        self.is_active()
            && self.endpoint.role == Role::Control
            && self.files_write_granted
            && self.routes.clipboard.is_some()
            && self
                .confirmed_clipboard_access
                .is_some_and(|access| access.write && access.files_write)
            && {
                let access = self.media_clipboard.access();
                access.write && access.files_write
            }
    }

    /// True while this controller still wants a Clipboard write + Files write route that is
    /// awaiting channel negotiation or rebinding (including soft-suspend until refocus). Once
    /// the host refuses the live bind, `desired.clipboard` is cleared and this becomes false
    /// while [`Self::clipboard_file_upload_ready`] is also false, so pending selections are
    /// never silently read or exported after a route refusal.
    pub fn clipboard_file_upload_negotiating(&self) -> bool {
        self.is_active()
            && self.endpoint.role == Role::Control
            && self.files_write_granted
            && self
                .desired
                .clipboard
                .is_some_and(|(access, _)| access.write && access.files_write)
    }

    /// True only when this controller attachment currently holds a bound clipboard route that
    /// negotiated both Clipboard read and Files read, with live host grants.
    pub fn clipboard_file_download_ready(&self) -> bool {
        let access = self.media_clipboard.access();
        self.is_active()
            && self.endpoint.role == Role::Control
            && self.files_read_granted
            && self.routes.clipboard.is_some()
            && self
                .confirmed_clipboard_access
                .is_some_and(|a| a.read && a.files_read)
            && access.read
            && access.files_read
    }

    fn queue_pending_file_cancel(&mut self, stream: [u8; 16]) -> bool {
        if self.pending_file_cancels.contains(&stream) {
            return true;
        }
        if self.pending_file_cancels.len() >= MAX_PENDING_FILE_CANCELS {
            // Fail closed instead of silently evicting an unretired host stream ID.
            self.pending_file_cancels_overflowed = true;
            return false;
        }
        self.pending_file_cancels.push(stream);
        true
    }

    /// Sends queued RWFC cancellations over a live, locally owned controller
    /// connection. Never retires a stream on an unowned/refused attachment.
    fn flush_pending_file_cancels(&mut self) {
        if self.pending_file_cancels.is_empty()
            || !self.capabilities.file_cancel
            || self.channels.is_none()
            || !self.is_active()
            || self.endpoint.role != Role::Control
        {
            return;
        }
        let streams = std::mem::take(&mut self.pending_file_cancels);
        let mut remaining = Vec::with_capacity(streams.len());
        let mut lost = false;
        for stream in streams {
            if lost {
                remaining.push(stream);
                continue;
            }
            let Some(channels) = self.channels.as_mut() else {
                remaining.push(stream);
                lost = true;
                continue;
            };
            if channels
                .cancel_file_stream(&mut self.controller, stream)
                .is_err()
            {
                remaining.push(stream);
                let closed = self
                    .channels
                    .as_mut()
                    .is_none_or(|channels| channels.transport().binding().is_err())
                    || self.controller.session().phase() != Phase::Attached;
                if closed {
                    lost = true;
                }
            }
        }
        self.pending_file_cancels = remaining;
        if lost {
            self.transport_failed = true;
        }
    }

    /// Attempts to retire an exact host stream; queues it for retry and forces
    /// a transport reset when the cancellation cannot be delivered now.
    fn retire_stream_or_reset(&mut self, stream: Option<[u8; 16]>) {
        let Some(stream) = stream else {
            return;
        };
        // Drain any already-queued cancellations first so a live transport frees capacity
        // before deciding whether `pending_file_cancels` has overflowed.
        self.flush_pending_file_cancels();
        let queued = self.queue_pending_file_cancel(stream);
        self.flush_pending_file_cancels();
        if queued && !self.pending_file_cancels.contains(&stream) {
            return;
        }
        if self.file_transport_lost() {
            self.transport_failed = true;
        } else if !self.transport_failed {
            self.needs_transport_reset = true;
        }
    }

    fn file_transport_lost(&mut self) -> bool {
        self.channels
            .as_mut()
            .is_some_and(|channels| channels.transport().binding().is_err())
            || self.controller.session().phase() != Phase::Attached
    }

    /// Updates host-advertised [`WorkstationCapabilities`] across `Channels`,
    /// clipboard image gating, pen/stylus lift safety, and microphone policy.
    pub fn set_capabilities(&mut self, capabilities: WorkstationCapabilities) {
        let had_pen = self.capabilities.pen_input;
        let prev_clip_img = self.capabilities.clipboard_image;
        self.capabilities = capabilities;
        if let Some(channels) = self.channels.as_mut() {
            channels.set_capabilities(capabilities);
        }
        self.media_clipboard
            .set_clipboard_image_capability(capabilities.clipboard_image);
        if had_pen && !capabilities.pen_input {
            self.release_active_pen();
        }
        if prev_clip_img != capabilities.clipboard_image
            && let Some((access, _)) = self.desired.clipboard
        {
            self.desired.clipboard = Some((access, capabilities.clipboard_image));
        }
        self.flush_pending_file_cancels();
        self.sync_microphone_channel();
        self.reconcile_channels();
    }

    /// Synchronizes live peripheral grants (`Playback`, `Microphone`, `Tablet`) from
    /// host `Status`/`Manage` updates, negotiating or stopping channels immediately.
    pub fn sync_peripheral_grants(
        &mut self,
        playback_granted: bool,
        mic_granted: bool,
        tablet_granted: bool,
    ) {
        self.mic_granted = mic_granted;
        if self.tablet_granted && !tablet_granted {
            self.release_active_pen();
        }
        self.tablet_granted = tablet_granted;
        self.desired.playback = self.is_active() && playback_granted;
        if !playback_granted {
            self.media_audio.set_playback_enabled(false);
            self.controller
                .stop_audio(nightjar_policy::workstation::AudioDirection::Playback);
            self.routes.playback = None;
            self.sync_channels();
        }
        self.sync_microphone_channel();
        self.reconcile_channels();
    }

    fn sync_microphone_channel(&mut self) {
        let allowed = self.is_active()
            && self.endpoint.role == Role::Control
            && self.mic_granted
            && self.capabilities.microphone;
        self.desired.microphone = allowed;
        if !allowed {
            self.media_audio.set_mic_enabled(false);
            self.controller
                .stop_audio(nightjar_policy::workstation::AudioDirection::Microphone);
            self.routes.microphone = None;
            self.sync_channels();
        }
    }

    /// Synchronously applies a user mute/unmute toggle on `mic_source` and
    /// adapter buffers (H6): mute immediately stops capture and zeroizes all
    /// staged/ring PCM; unmute revalidates active session, controller role,
    /// capability, grant, host attachment, and live microphone route.
    pub fn set_microphone_muted<M: WorkMicSource + ?Sized>(
        &mut self,
        mic_source: &mut M,
        muted: bool,
        mic_attached: bool,
    ) -> Result<bool, String> {
        if muted {
            self.media_audio.set_mic_muted_with_source(mic_source, true);
            return Ok(true);
        }
        let allowed = self.is_active()
            && self.endpoint.role == Role::Control
            && self.capabilities.microphone
            && self.mic_granted
            && mic_attached
            && self.routes.microphone.is_some();
        if !allowed {
            self.media_audio.set_mic_muted_with_source(mic_source, true);
            return Err(
                en("Microphone cannot be unmuted until active controller consent, capability, and host attachment are live.")
                    .to_owned(),
            );
        }
        // H6: Explicitly restore `mic_enabled = true` before unmuting so `mute -> poll -> unmute`
        // resumes live microphone capture immediately!
        self.media_audio.set_mic_enabled(true);
        self.media_audio
            .set_mic_muted_with_source(mic_source, false);
        Ok(false)
    }

    /// Emits a clean zero-pressure pen-lift on the active input route if pen contact is held (H3).
    pub fn release_active_pen(&mut self) {
        let lift = self.media_input.take_pen_lift_sample();
        if let (Some(channels), Some(route)) = (self.channels.as_mut(), self.routes.input.as_ref())
        {
            if channels.pen_held(route) {
                let _ = channels.release_pen(&mut self.controller, route);
            } else if let Some(sample) = lift {
                let _ = channels.send_pen(&mut self.controller, route, sample);
            }
        }
    }

    #[cfg(test)]
    pub fn set_webauthn_backend(&mut self, backend: Arc<dyn WorkWebAuthnBackend>) {
        self.webauthn.set_backend(backend);
    }

    /// Binds an established `nightjar_core::work_connection::Channels` (opened over
    /// TLS 1.3 ALPN `rubylight-work/1`) into this session runtime.
    pub fn attach_channels(&mut self, mut channels: Channels) {
        channels.set_capabilities(self.capabilities);
        if let Some(mut old) = self.channels.replace(channels) {
            old.close(&mut self.controller);
            for stream in old.into_unconfirmed_file_cancels() {
                self.queue_pending_file_cancel(stream);
            }
        }
        self.routes.clear();
        self.confirmed_clipboard_access = None;
        self.pending_clipboard_bind = None;
        self.pending_service_bind = None;
        self.pending_input_surface = None;
        self.input_blocked_surface = None;
        self.pending_video = None;
        self.abort_pending_file(en("Connection lost; confirm resume after reattaching."));
        self.transport_failed = false;
        self.flush_pending_file_cancels();
    }

    /// Returns true if any `RWBN` negotiation or blocking interleaved clipboard
    /// write is currently in flight on the transport (H2 + H4).
    pub fn has_in_flight_rwbn(&mut self) -> bool {
        self.pending_video.is_some()
            || self.pending_file.is_some()
            || self.pending_service_bind.is_some()
            || self.channels.as_mut().is_some_and(|c| {
                c.transport().awaiting_reply() || c.transport().clipboard_write_pending()
            })
    }

    /// Negotiates a fresh authenticated `work_video` track set (`RWBN` kind 5/6)
    /// against the host listener (B1). Caller must have no `Service::Input` bound
    /// and no other `RWBN` in flight.
    fn begin_video_negotiation(&mut self) -> Result<(), VideoError> {
        if !self.is_active() || self.routes.input.is_some() || self.has_in_flight_rwbn() {
            return Err(VideoError::Conflict);
        }
        let next_rev = self.video_revision.saturating_add(1).max(1);
        let pending = work_video::Pending::new(&mut self.controller, self.stamp, next_rev)?;
        let workspace = self.video_workspace;
        let Some(channels) = self.channels.as_mut() else {
            return Err(VideoError::Unavailable);
        };
        let tls = channels
            .transport()
            .binding()
            .map_err(|_| VideoError::Unavailable)?;
        let (negotiation, bytes) = pending.negotiate(&self.controller, tls, workspace)?;
        if channels.transport().send(&bytes).is_err() {
            self.transport_failed = true;
            return Err(VideoError::Unavailable);
        }
        self.pending_video = Some(PendingVideoNegotiation {
            revision: next_rev,
            request_gen: self.video_request_gen.max(1),
            negotiation,
        });
        // B1: Keep `self.desired.video = true` until host replies `Ok(...)` so rejected or
        // interrupted video negotiation never silently drops the desired video request!
        Ok(())
    }

    fn stop_input_route(&mut self) {
        self.release_active_pen();
        self.routes.input_surface = None;
        if let Some(route) = self.routes.input.take()
            && let Some(channels) = self.channels.as_mut()
            && channels.stop(&mut self.controller, &route).is_err()
        {
            self.transport_failed = true;
        }
    }

    /// Requests a fresh host-authenticated `work_video` layout/track subscription
    /// (`RWBN` kind 5/6) after display geometry, app launch/close/transfer, or presentation
    /// changes (B1). Retires `Service::Input` first to satisfy host `listener.rs:551`.
    pub fn request_video_renegotiation(&mut self) {
        if !self.is_active() || self.channels.is_none() {
            return;
        }
        self.video_request_gen = self.video_request_gen.saturating_add(1).max(1);
        self.video_retry_attempts = 0;
        self.video_terminal_error = None;
        self.pending_video_error_notice = None;
        self.desired.video = true;
        if self.routes.input.is_some() {
            self.stop_input_route();
            if self.transport_failed {
                return;
            }
        }
        self.reconcile_channels();
    }

    /// Consumes a host `RWBN` kind 5/6 video reply, installs the authenticated
    /// tracks into `WindowController`, reconciles native windows (releasing overlay GUI
    /// textures BEFORE any renderer destruction, H1, and clearing all surfaces if empty),
    /// and retries or surfaces explicit failure on rejection instead of dropping `desired.video` (B1).
    fn handle_video_negotiation_reply_with_hook<S: WindowedWorkVideoSink>(
        &mut self,
        reply: &[u8],
        sink: &mut S,
        before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> bool {
        let Some(pending) = self.pending_video.take() else {
            return false;
        };
        let accept_result = {
            let Some(channels) = self.channels.as_mut() else {
                return false;
            };
            match channels.transport().binding() {
                Ok(tls) => pending.negotiation.accept(&mut self.controller, tls, reply),
                Err(_) => Err(VideoError::Unavailable),
            }
        };
        match accept_result {
            Ok((video, _release_report)) => {
                self.video = Some(video);
                self.video_revision = pending.revision;
                self.video_retry_attempts = 0;
                self.video_terminal_error = None;
                self.pending_video_error_notice = None;
                self.video_keyframe_needed_on_resume = false;
                if pending.request_gen >= self.video_request_gen {
                    self.desired.video = false;
                }
                self.has_host_video_tracks = true;
                self.authenticated_window_apps.clear();
                self.authenticated_apps_video_revision = None;
                self.authenticated_apps_track_count = 0;
                self.pending_decode_pictures.clear();
                let _ = self
                    .windows
                    .sync_from_controller_with_hook(&self.controller, before_destroy);
                if self.soft_suspended {
                    // H2: If a previously in-flight video reply arrived while soft-suspended,
                    // keep windows cleared and mark every surface as needing a fresh keyframe!
                    self.media_video.clear_all(sink);
                    self.windows.clear_all_frames();
                    self.mark_all_surfaces_idr_needed(None);
                    self.video_keyframe_needed_on_resume = true;
                } else if let Some(applied) = self.controller.snapshot() {
                    if applied.surfaces.is_empty() {
                        self.media_video.clear_all(sink);
                    } else {
                        let live: Vec<SurfaceKey> =
                            applied.surfaces.iter().map(|s| s.key).collect();
                        self.media_video.retain_surfaces(&live, sink);
                    }
                    if self
                        .input_blocked_surface
                        .is_some_and(|blocked| !applied.surfaces.iter().any(|s| s.key == blocked))
                    {
                        self.input_blocked_surface = None;
                    }
                    if self.endpoint.role == Role::Control
                        && self
                            .desired
                            .input
                            .is_none_or(|key| !applied.surfaces.iter().any(|s| s.key == key))
                    {
                        self.desired.input = applied.focused;
                    }
                } else {
                    self.media_video.clear_all(sink);
                }
                self.refresh_authenticated_window_apps();
                self.reconcile_channels();
                true
            }
            Err(err) => {
                // B1: Preserve `self.desired.video = true`; retry wire refusals / transient
                // failures up to MAX_VIDEO_NEGOTIATION_RETRIES (wire REFUSED maps to `Denied`),
                // then surface explicit terminal error without starving other channels.
                self.desired.video = true;
                if matches!(
                    err,
                    VideoError::Denied | VideoError::Conflict | VideoError::Unavailable
                ) && self.video_retry_attempts < MAX_VIDEO_NEGOTIATION_RETRIES
                {
                    self.video_retry_attempts = self.video_retry_attempts.saturating_add(1);
                } else {
                    self.video_terminal_error = Some(err);
                    self.pending_video_error_notice = Some(en(
                        "Workstation video negotiation was rejected by the host.",
                    ));
                }
                self.reconcile_channels();
                false
            }
        }
    }

    fn refresh_authenticated_window_apps(&mut self) {
        let Some(video) = self.video.as_ref() else {
            return;
        };
        let Some((track_count, any_unpresented)) = video.track_presentation_state() else {
            return;
        };
        if any_unpresented {
            return;
        }
        let revision = self.video_revision;
        if self.authenticated_apps_video_revision == Some(revision)
            && self.authenticated_apps_track_count == track_count
        {
            return;
        }
        let Ok((_, scene)) = video.workspace_scene(&self.controller) else {
            return;
        };
        let Some(snapshot) = self.controller.snapshot() else {
            return;
        };
        let mut keys: Vec<SurfaceKey> = snapshot.surfaces.iter().map(|s| s.key).collect();
        keys.sort();
        if keys.len() == scene.applications.len() {
            self.authenticated_window_apps.clear();
            for (key, app) in keys.into_iter().zip(scene.applications.iter()) {
                self.authenticated_window_apps.insert(key, app.id);
            }
            self.authenticated_apps_video_revision = Some(revision);
            self.authenticated_apps_track_count = track_count;
        }
    }

    /// Serializes single-in-flight `RWBN` negotiations between desired and confirmed
    /// channel state (H2). Safe to invoke after presentation receipts, replies, focus
    /// changes, grant updates, and soft teardown recovery.
    pub fn reconcile_channels(&mut self) {
        if !self.is_active() || self.channels.is_none() || self.transport_failed {
            return;
        }
        if self.has_in_flight_rwbn() {
            return;
        }

        // H2: While soft-teardown (focus loss or local input release) is active, NEVER start
        // video negotiation or reopen input, playback, microphone, clipboard, or WebAuthn
        // channels until explicit refocus!
        if self.soft_suspended {
            return;
        }

        // 1. Video renegotiation takes priority (requires Service::Input retired first).
        if self.desired.video && self.video_terminal_error.is_none() {
            if self.routes.input.is_some() {
                self.stop_input_route();
                if self.transport_failed {
                    return;
                }
            }
            if self.begin_video_negotiation().is_ok() {
                return;
            }
        }

        // 2. Focused-surface input route (controller-only). A refused or
        // host-stopped surface waits for an explicit focus/pointer gesture so
        // every presented frame cannot trigger a rebind loop.
        if self.endpoint.role == Role::Control
            && let Some(target) = self.desired.input
            && self.input_blocked_surface != Some(target)
            && self.routes.input_surface != Some(target)
        {
            if self.routes.input.is_some() {
                self.stop_input_route();
                if self.transport_failed {
                    return;
                }
                let _ = self.windows.focus_surface(&mut self.controller, target);
            }
            if self.begin_input(target).is_ok() {
                return;
            }
        }

        // 3. Playback audio route.
        if self.desired.playback
            && self.routes.playback.is_none()
            && self.begin_audio(AudioDirection::Playback).is_ok()
        {
            return;
        }

        // 4. Isolated microphone route (controller-only).
        if self.desired.microphone
            && self.endpoint.role == Role::Control
            && self.routes.microphone.is_none()
            && self.begin_audio(AudioDirection::Microphone).is_ok()
        {
            return;
        }

        // 5. Clipboard route (controller-only).
        if let Some((access, interleaved)) = self.desired.clipboard
            && (access.read || access.write)
            && self.routes.clipboard.is_none()
            && self.begin_clipboard(access, interleaved).is_ok()
        {
            return;
        }

        // 6. WebAuthn security key route (controller-only).
        if self.desired.webauthn
            && self.endpoint.role == Role::Control
            && self.routes.webauthn.is_none()
        {
            let _ = self.begin_webauthn();
        }
    }

    /// Reconciles a new host [`SurfaceSnapshot`] across `WindowController`,
    /// `MultiWindowManager`, and `WorkVideoAdapter`. Empty inventories clear
    /// all previous surfaces and cached video frames cleanly (B1).
    pub fn reconcile_snapshot<S: WorkVideoSink>(
        &mut self,
        snapshot: SurfaceSnapshot,
        sink: &mut S,
    ) -> Result<ReconcileReport, WindowError> {
        self.reconcile_snapshot_with_hook(snapshot, sink, |_| {})
    }

    /// Reconciles a new host [`SurfaceSnapshot`], invoking `before_destroy` STRICTLY BEFORE
    /// destroying any managed window or SDL renderer (H1).
    pub fn reconcile_snapshot_with_hook<S: WorkVideoSink>(
        &mut self,
        snapshot: SurfaceSnapshot,
        sink: &mut S,
        before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> Result<ReconcileReport, WindowError> {
        let report = self.windows.reconcile_snapshot_with_hook(
            &mut self.controller,
            snapshot,
            before_destroy,
        )?;
        if let Some(applied) = self.controller.snapshot() {
            if applied.surfaces.is_empty() {
                self.pending_decode_pictures.clear();
                self.media_video.clear_all(sink);
            } else {
                let live: Vec<SurfaceKey> = applied.surfaces.iter().map(|s| s.key).collect();
                self.pending_decode_pictures
                    .retain(|_, ticket| live.contains(&ticket.surface));
                self.media_video.retain_surfaces(&live, sink);
            }
        } else {
            self.pending_decode_pictures.clear();
            self.media_video.clear_all(sink);
        }
        self.sync_channels();
        Ok(report)
    }

    /// Accepts a presented frame for one surface and advances `WindowController`.
    #[cfg(test)]
    pub fn accept_surface_frame(&mut self, frame: SurfaceFrame) -> Result<(), WindowError> {
        self.windows
            .accept_surface_frame(&mut self.controller, frame)?;
        self.has_presented_frame = true;
        self.reconcile_channels();
        Ok(())
    }

    /// Decodes and renders an authenticated `work_video::Picture` onto native
    /// managed windows BEFORE `work_video::Video::present` records a presentation
    /// receipt on `WindowController` (B1). Never fabricates a receipt when
    /// decode or presentation fails.
    pub fn present_video_picture<S: WindowedWorkVideoSink>(
        &mut self,
        picture: Picture,
        sink: &mut S,
    ) -> Result<(), VideoError> {
        if self.soft_suspended {
            // H2: Drop incoming decoded video frames while soft-suspended so cleared windows
            // are never repainted after focus loss, and demand a fresh keyframe on resume!
            self.media_video.mark_idr_needed(picture.surface());
            self.video_keyframe_needed_on_resume = true;
            return Ok(());
        }
        let Some(video) = self.video.as_mut() else {
            return Err(VideoError::Unavailable);
        };
        let surface = picture.surface();
        let revision = picture.revision();
        {
            let mut bridge = NativePresentBridge {
                sink,
                windows: &mut self.windows,
            };
            self.media_video
                .present_picture(video, &mut self.controller, picture, &mut bridge)?;
        }
        self.windows.mark_presented_revision(surface, revision);
        self.has_presented_frame = true;
        self.refresh_authenticated_window_apps();
        self.reconcile_channels();
        Ok(())
    }

    /// Switches presentation mode seamlessly (`Desktop` <-> `AppWindows` <-> `SingleMonitor`)
    /// without ending the Work session.
    #[cfg(test)]
    pub fn switch_presentation(&mut self, mode: PresentationMode) {
        self.windows.set_presentation_mode(mode);
    }

    /// Validate the complete transition before changing either the launcher
    /// model or the runtime. A monitor selection inside Desktop keeps the
    /// same scope and binding. A real scope change rotates the binding.
    pub(super) fn accepts_presentation_switch(
        &self,
        mode: PresentationMode,
        ticket: &AttachmentTicket,
    ) -> bool {
        let target = match mode {
            PresentationMode::AppWindows => "apps",
            PresentationMode::Desktop | PresentationMode::SingleMonitor { .. } => "desktop",
        };
        let previous = self.ticket.resume_binding.as_deref();
        let next = ticket.resume_binding.as_deref();
        self.is_active()
            && self.endpoint.role == Role::Control
            && ticket.role == WireRole::Control
            && ticket.work_alpn == WORK_ALPN
            && ticket.work_port == self.endpoint.work_port
            && ticket.generation == self.ticket.generation
            && ticket.attachment_token == self.ticket.attachment_token
            && ticket.scope == target
            && if self.ticket.scope == target {
                previous == next && next.is_none_or(valid_resume_binding)
            } else {
                rotated_switch_binding(previous, next)
            }
    }

    /// Keep the local presentation identity stable for file handles while
    /// replacing the authenticated scope and continuity proof for reattach.
    pub fn apply_confirmed_presentation_switch(
        &mut self,
        mode: PresentationMode,
        ticket: AttachmentTicket,
    ) {
        if !self.accepts_presentation_switch(mode, &ticket) {
            return;
        }
        self.endpoint.scope_label = ticket.scope.clone();
        self.ticket = ticket;
        self.windows.set_presentation_mode(mode);
    }

    /// Requests audio binding (Playback or Microphone) on the live TLS `Channels`.
    pub fn begin_audio(&mut self, direction: AudioDirection) -> Result<(), AudioError> {
        if self.has_in_flight_rwbn() {
            return Err(AudioError::Conflict);
        }
        let Some(channels) = self.channels.as_mut() else {
            return Err(AudioError::Unavailable);
        };
        channels.begin_audio(&mut self.controller, direction)?;
        self.pending_service_bind = Some(match direction {
            AudioDirection::Playback => Service::Playback,
            AudioDirection::Microphone => Service::Microphone,
        });
        Ok(())
    }

    /// Requests clipboard binding on the live TLS `Channels` with host-bounded `access`.
    pub fn begin_clipboard(
        &mut self,
        access: ClipboardAccess,
        interleaved: bool,
    ) -> Result<(), ClipboardError> {
        if self.has_in_flight_rwbn() {
            return Err(ClipboardError::Conflict);
        }
        let Some(channels) = self.channels.as_mut() else {
            return Err(ClipboardError::Unavailable);
        };
        let baseline = self.media_clipboard.current_revision();
        if interleaved {
            channels.begin_interleaved_clipboard(&mut self.controller, access, baseline)?;
        } else {
            channels.begin_clipboard(&mut self.controller, access, baseline)?;
        }
        self.pending_service_bind = Some(Service::Clipboard);
        // H5: Snapshot the exact permissions & interleaved mode sent in this pending bind!
        self.pending_clipboard_bind = Some((access, interleaved));
        self.media_clipboard.set_access(access);
        Ok(())
    }

    /// Requests focused-surface input binding on the live TLS `Channels`.
    pub fn begin_input(&mut self, surface: SurfaceKey) -> Result<(), InputError> {
        if self.has_in_flight_rwbn() {
            return Err(InputError::Conflict);
        }
        let Some(channels) = self.channels.as_mut() else {
            return Err(InputError::Unavailable);
        };
        channels.begin_input(&mut self.controller, surface)?;
        self.pending_service_bind = Some(Service::Input);
        self.pending_input_surface = Some(surface);
        if self.input_blocked_surface == Some(surface) {
            self.input_blocked_surface = None;
        }
        Ok(())
    }

    /// Requests controller-only `Service::WebAuthn` (`RWWA` v1) channel binding
    /// on the live TLS `Channels`. Requires `Role::Control`, a live
    /// `security_key` peripheral grant, and verified host `capabilities.security_key`.
    pub fn begin_webauthn(&mut self) -> Result<(), WebAuthnError> {
        if self.endpoint.role != Role::Control
            || !self.webauthn_granted
            || !self.webauthn_capability
        {
            return Err(WebAuthnError::Denied);
        }
        if self.has_in_flight_rwbn() {
            return Err(WebAuthnError::Conflict);
        }
        let Some(channels) = self.channels.as_mut() else {
            return Err(WebAuthnError::Unavailable);
        };
        channels.begin_webauthn(&mut self.controller)?;
        self.pending_service_bind = Some(Service::WebAuthn);
        Ok(())
    }

    /// Synchronizes live `security_key` grant and host capability flags.
    /// Negotiates `Service::WebAuthn` when `Role::Control` + `granted` + `capability`
    /// are all active; revoking either immediately cancels any in-flight ceremony,
    /// clears the banner, and stops `Service::WebAuthn`.
    pub fn sync_webauthn_policy(&mut self, granted: bool, capability: bool) {
        self.webauthn_granted = granted;
        self.webauthn_capability = capability;
        let allowed = self.endpoint.role == Role::Control && granted && capability;
        self.desired.webauthn = allowed;
        if !allowed {
            if let Some(cancel_out) = self.webauthn.set_grant_live(false) {
                self.send_webauthn_outbound(cancel_out);
            }
            self.controller.stop_webauthn();
            self.routes.webauthn = None;
            self.sync_channels();
        } else {
            let _ = self.webauthn.set_grant_live(true);
            self.reconcile_channels();
        }
    }

    /// Handles explicit user approval from the RP ID confirmation banner.
    pub fn handle_webauthn_approve(&mut self, ceremony_id: [u8; 16]) -> bool {
        let before = self.webauthn.state().clone();
        if let Some(out) = self.webauthn.approve(ceremony_id, Instant::now()) {
            self.send_webauthn_outbound(out);
        }
        self.webauthn.state() != &before
    }

    /// Handles explicit user cancellation from the RP ID confirmation banner.
    pub fn handle_webauthn_cancel(&mut self, ceremony_id: [u8; 16]) -> bool {
        let before = self.webauthn.state().clone();
        if let Some(out) = self.webauthn.cancel(Some(ceremony_id)) {
            self.send_webauthn_outbound(out);
        }
        self.webauthn.state() != &before
    }

    /// Non-blocking WebAuthn bridge tick: enforces ceremony timeouts and seals
    /// any completed background authenticator response over `RWWA`.
    pub fn poll_webauthn(&mut self) -> bool {
        let before = self.webauthn.state().clone();
        let outbound = self.webauthn.poll(Instant::now());
        let sent_any = !outbound.is_empty();
        for item in outbound {
            self.send_webauthn_outbound(item);
        }
        sent_any || self.webauthn.state() != &before
    }

    fn send_webauthn_outbound(&mut self, out: WebAuthnOutbound) {
        let (Some(channels), Some(route)) = (self.channels.as_mut(), self.routes.webauthn.as_ref())
        else {
            return;
        };
        match out {
            WebAuthnOutbound::Version { api_version } => {
                let _ = channels.send_webauthn_version(&mut self.controller, route, api_version);
            }
            WebAuthnOutbound::Response {
                ceremony_id,
                status,
                cbor,
            } => {
                let _ = channels.send_webauthn_response(
                    &mut self.controller,
                    route,
                    ceremony_id,
                    status,
                    &cbor,
                );
            }
            WebAuthnOutbound::Cancel {
                ceremony_id,
                reason,
            } => {
                let _ =
                    channels.send_webauthn_cancel(&mut self.controller, route, ceremony_id, reason);
            }
        }
    }

    /// Validates and ingests one `RWVD` video datagram record received on the
    /// authenticated `rubylight-work/1` TLS stream (`ChannelEvent::Other`), feeding
    /// the sealed AES-GCM `RWVS` payload into `self.video` and presenting any
    /// completed [`Picture`] through `sink` (B1).
    pub fn ingest_rwvd_record<S: WindowedWorkVideoSink>(
        &mut self,
        bytes: &[u8],
        sink: &mut S,
    ) -> bool {
        let Some(record) = parse_rwvd_record(bytes, self.stamp.generation) else {
            return false;
        };
        let surface = SurfaceKey::new(
            WindowId::new(record.window),
            Incarnation::new(record.incarnation),
        );
        // H2: While soft-suspended (focus loss / ReleaseInput), drop/ignore incoming video
        // datagrams instead of decoding or repainting cleared windows, and mark IDR needed
        // so refocus requests a fresh keyframe cleanly!
        if self.soft_suspended {
            self.media_video.mark_idr_needed(surface);
            self.video_keyframe_needed_on_resume = true;
            return false;
        }
        let Some(video) = self.video.as_mut() else {
            return false;
        };
        let now_us = self.started_at.elapsed().as_micros() as u64;
        let received = match video.receive(&self.controller, surface, record.payload, now_us) {
            Ok(received) => received,
            Err(_) => return false,
        };
        if received.request_keyframe {
            self.media_video.mark_idr_needed(surface);
        }
        if let Some(picture) = received.picture {
            if sink.supports_async_decode() {
                return self.enqueue_video_picture_async(picture, sink);
            }
            return self.present_video_picture(picture, sink).is_ok();
        }
        true
    }

    fn enqueue_video_picture_async<S: WindowedWorkVideoSink>(
        &mut self,
        picture: Picture,
        sink: &mut S,
    ) -> bool {
        let surface = picture.surface();
        let revision = picture.revision();
        if self.soft_suspended {
            self.media_video.mark_idr_needed(surface);
            self.video_keyframe_needed_on_resume = true;
            return false;
        }
        let needs_idr = self.media_video.needs_idr(surface);
        let Some(video) = self.video.as_mut() else {
            return false;
        };
        let Ok((track, frame, ticket)) = video.begin_present(&self.controller, picture, needs_idr)
        else {
            self.media_video.mark_idr_needed(surface);
            return false;
        };
        let job_id = self.next_decode_job_id;
        self.next_decode_job_id = self.next_decode_job_id.wrapping_add(1).max(1);
        let is_idr = frame.frame_type == FrameType::Idr;
        let queued =
            sink.enqueue_async_frame(job_id, surface, track, frame.number, is_idr, frame.data());
        if queued {
            self.pending_decode_pictures.insert(
                job_id,
                PendingDecodeTicket {
                    picture: ticket,
                    surface,
                    revision,
                    frame_number: frame.number,
                    frame_type: frame.frame_type,
                },
            );
            true
        } else {
            video.abort_present(ticket, frame.number);
            self.media_video.mark_idr_needed(surface);
            false
        }
    }

    /// Pulls any newly completed frames from the async decode worker, uploads or presents
    /// them to native windows, and records presentation receipts strictly after render.
    pub fn drain_decoded_video<S: WindowedWorkVideoSink>(&mut self, sink: &mut S) -> usize {
        if !sink.supports_async_decode() {
            return 0;
        }
        if self.soft_suspended {
            let pending = std::mem::take(&mut self.pending_decode_pictures);
            if !pending.is_empty() {
                for (_, ticket) in pending {
                    if let Some(video) = self.video.as_mut() {
                        video.abort_present(ticket.picture, ticket.frame_number);
                    }
                    self.media_video.mark_idr_needed(ticket.surface);
                }
                self.video_keyframe_needed_on_resume = true;
            }
            return 0;
        }
        let outcomes = sink.drain_async_frames_to_windows(&mut self.windows);
        if outcomes.is_empty() {
            return 0;
        }
        let mut presented_any = 0usize;
        let mut failed_surfaces: Vec<SurfaceKey> = Vec::new();
        for outcome in outcomes {
            match outcome.kind {
                DecodeOutcomeKind::Superseded => {
                    self.pending_decode_pictures.remove(&outcome.job_id);
                }
                DecodeOutcomeKind::Failed => {
                    if let Some(ticket) = self.pending_decode_pictures.remove(&outcome.job_id) {
                        if let Some(video) = self.video.as_mut() {
                            video.abort_present(ticket.picture, ticket.frame_number);
                        }
                        self.media_video.mark_idr_needed(ticket.surface);
                        if !failed_surfaces.contains(&ticket.surface) {
                            failed_surfaces.push(ticket.surface);
                        }
                    }
                }
                DecodeOutcomeKind::Ready => {
                    let Some(ticket) = self.pending_decode_pictures.remove(&outcome.job_id) else {
                        continue;
                    };
                    if outcome.is_idr {
                        failed_surfaces.retain(|&s| s != ticket.surface);
                    } else if failed_surfaces.contains(&ticket.surface) {
                        if let Some(video) = self.video.as_mut() {
                            video.abort_present(ticket.picture, ticket.frame_number);
                        }
                        self.media_video.mark_idr_needed(ticket.surface);
                        continue;
                    }
                    let Some(video) = self.video.as_mut() else {
                        continue;
                    };
                    if video
                        .complete_present(
                            &mut self.controller,
                            ticket.picture,
                            ticket.frame_number,
                            ticket.frame_type,
                        )
                        .is_ok()
                    {
                        self.media_video
                            .record_presented_frame(PresentedSurfaceFrame {
                                surface: ticket.surface,
                                revision: ticket.revision,
                                width: outcome.width,
                                height: outcome.height,
                                format: outcome.format,
                                hdr: outcome.hdr,
                                full_range: outcome.full_range,
                                frame_number: ticket.frame_number,
                                is_idr: outcome.is_idr,
                                payload: Vec::new(),
                            });
                        self.media_video.clear_idr_needed(ticket.surface);
                        self.windows
                            .mark_presented_revision(ticket.surface, ticket.revision);
                        self.has_presented_frame = true;
                        self.refresh_authenticated_window_apps();
                        self.reconcile_channels();
                        presented_any += 1;
                    } else {
                        self.media_video.mark_idr_needed(ticket.surface);
                        if !failed_surfaces.contains(&ticket.surface) {
                            failed_surfaces.push(ticket.surface);
                        }
                    }
                }
            }
        }
        presented_any
    }

    /// Polls incoming framed records on the live TLS `Channels` non-blockingly and
    /// routes clipboard pastes, audio blocks, and route lifecycle transitions (H2).
    pub fn poll_channels(&mut self) -> Result<Option<ChannelEvent>, WireError> {
        if self.transport_failed {
            return Err(WireError::Unavailable);
        }
        let Some(channels) = self.channels.as_mut() else {
            return Ok(None);
        };
        let expected = self
            .media_clipboard
            .access()
            .read
            .then(|| self.media_clipboard.current_revision());
        let clipboard = &mut self.media_clipboard;
        let event = channels.receive(
            &mut self.controller,
            expected,
            |rev, item| {
                clipboard
                    .accept_remote_item(rev, item)
                    .map(|(next, _)| next)
            },
            false,
        )?;
        let mut webauthn_records = Vec::new();
        let mut reconcile_after = false;
        let mut retire_stale_routes: Vec<Route> = Vec::new();
        if let Some(ev) = &event {
            match ev {
                ChannelEvent::Bound(route) => {
                    if self.pending_service_bind == Some(route.service()) {
                        self.pending_service_bind = None;
                    }
                    let bound_surface = if route.service() == Service::Input {
                        self.pending_input_surface
                            .take()
                            .or_else(|| self.controller.focused())
                    } else {
                        None
                    };
                    let negotiated_clipboard = if route.service() == Service::Clipboard {
                        self.pending_clipboard_bind.take()
                    } else {
                        None
                    };
                    // H2 + H5: Reject/retire late or superseded binds immediately!
                    // - Any channel bound while `soft_suspended` (focus loss / ReleaseInput)
                    // - Late Input bind when `desired.input` is `None` OR points to another surface
                    // - Late Playback / Microphone / WebAuthn bind whose grant/desire was revoked
                    // - Late Clipboard bind whose negotiated permissions differ from live `desired`
                    let stale_bind = self.soft_suspended
                        || match route.service() {
                            Service::Input => {
                                self.desired.input.is_none() || bound_surface != self.desired.input
                            }
                            Service::Playback => !self.desired.playback,
                            Service::Microphone => !self.desired.microphone,
                            Service::Clipboard => {
                                negotiated_clipboard.is_none()
                                    || negotiated_clipboard != self.desired.clipboard
                            }
                            Service::WebAuthn => !self.desired.webauthn,
                        };
                    if stale_bind {
                        retire_stale_routes.push(route.clone());
                        match route.service() {
                            Service::Playback => self.media_audio.set_playback_enabled(false),
                            Service::Microphone => self.media_audio.set_mic_enabled(false),
                            Service::Clipboard => {
                                self.confirmed_clipboard_access = None;
                                self.media_clipboard.teardown();
                                if let Some((desired_access, _)) = self.desired.clipboard {
                                    self.media_clipboard.set_access(desired_access);
                                }
                            }
                            Service::Input | Service::WebAuthn => {}
                        }
                    } else {
                        self.routes.set(route.clone(), bound_surface);
                        match route.service() {
                            Service::Playback => self.media_audio.set_playback_enabled(true),
                            Service::Microphone => self.media_audio.set_mic_enabled(true),
                            Service::Clipboard => {
                                // H5: Record the ACTUALLY NEGOTIATED permissions snapshot, never
                                // blindly copying `self.desired.clipboard`.
                                if let Some((negotiated_access, _)) = negotiated_clipboard {
                                    self.confirmed_clipboard_access = Some(negotiated_access);
                                    self.media_clipboard.set_access(negotiated_access);
                                }
                            }
                            Service::Input => self.input_blocked_surface = None,
                            Service::WebAuthn => {}
                        }
                    }
                    reconcile_after = true;
                }
                ChannelEvent::Stopped(route) => {
                    let stopped_input_surface = (route.service() == Service::Input)
                        .then(|| self.routes.input_surface.or(self.pending_input_surface))
                        .flatten();
                    if self.pending_service_bind == Some(route.service()) {
                        self.pending_service_bind = None;
                    }
                    self.routes.clear_matching(route);
                    match route.service() {
                        Service::Playback => self.media_audio.set_playback_enabled(false),
                        Service::Microphone => self.media_audio.set_mic_enabled(false),
                        Service::Clipboard => {
                            self.pending_clipboard_bind = None;
                            self.confirmed_clipboard_access = None;
                            self.media_clipboard.teardown();
                        }
                        Service::Input => {
                            self.pending_input_surface = None;
                            let _ = self.media_input.release_all_held(&mut self.controller);
                            // A host-initiated stop (or a locally rejected late
                            // bind for the still-desired surface) must not
                            // immediately rebind from every presented frame.
                            if self.endpoint.role == Role::Control
                                && self.desired.input.is_some()
                                && stopped_input_surface
                                    .is_none_or(|stopped| Some(stopped) == self.desired.input)
                            {
                                self.input_blocked_surface = self.desired.input;
                            }
                        }
                        Service::WebAuthn => self.webauthn.on_channel_stopped(),
                    }
                    reconcile_after = true;
                }
                ChannelEvent::Refused(service) => {
                    if self.pending_service_bind == Some(*service) {
                        self.pending_service_bind = None;
                    }
                    match service {
                        Service::Playback => {
                            self.desired.playback = false;
                            self.media_audio.set_playback_enabled(false);
                        }
                        Service::Microphone => {
                            self.desired.microphone = false;
                            self.media_audio.set_mic_enabled(false);
                        }
                        Service::Clipboard => {
                            let refused_bind = self.pending_clipboard_bind.take();
                            self.confirmed_clipboard_access = None;
                            // H5: Compare the refused pending bind against live `desired.clipboard`.
                            // If the refused bind was obsolete (e.g. old read/write bind refused
                            // after grants narrowed to read-only), keep the newer `desired.clipboard`
                            // so `reconcile_channels` immediately renegotiates it!
                            let refused_is_obsolete = self.desired.clipboard.is_some()
                                && refused_bind != self.desired.clipboard;
                            if refused_is_obsolete {
                                self.media_clipboard.teardown();
                                if let Some((desired_access, _)) = self.desired.clipboard {
                                    self.media_clipboard.set_access(desired_access);
                                }
                            } else {
                                self.desired.clipboard = None;
                                self.media_clipboard.teardown();
                            }
                        }
                        Service::Input => {
                            let refused_surface =
                                self.pending_input_surface.take().or(self.desired.input);
                            // A refusal for an older surface after focus already moved
                            // to a new target is obsolete; keep the new target desired.
                            let refused_is_obsolete = self.desired.input.is_some()
                                && refused_surface
                                    .is_some_and(|surface| Some(surface) != self.desired.input);
                            if !refused_is_obsolete {
                                if self.endpoint.role == Role::Control {
                                    self.input_blocked_surface = refused_surface;
                                }
                                // Clear desired input on refusal so we do not tight-loop
                                // until an explicit focus or pointer gesture retries it.
                                self.desired.input = None;
                                let _ = self.media_input.release_all_held(&mut self.controller);
                            }
                        }
                        Service::WebAuthn => {
                            self.desired.webauthn = false;
                            self.webauthn.on_channel_stopped();
                        }
                    }
                    reconcile_after = true;
                }
                ChannelEvent::Received(route) if route.service() == Service::Playback => {
                    let audio = &mut self.media_audio;
                    let _ = channels.play_with_started(&self.controller, route, |pcm, started| {
                        audio.push_playback_block(pcm, started, Instant::now())
                    });
                }
                ChannelEvent::Received(route) if route.service() == Service::WebAuthn => {
                    while let Ok(Some(record)) = channels.take_webauthn(&self.controller, route) {
                        webauthn_records.push(record);
                    }
                }
                _ => {}
            }
        }
        for stale_route in retire_stale_routes {
            if let Some(channels) = self.channels.as_mut()
                && channels.stop(&mut self.controller, &stale_route).is_err()
            {
                self.transport_failed = true;
            }
            self.routes.clear_matching(&stale_route);
        }
        for record in webauthn_records {
            let outbound = self.webauthn.handle_incoming(record, Instant::now());
            for item in outbound {
                self.send_webauthn_outbound(item);
            }
        }
        if reconcile_after {
            self.reconcile_channels();
        }
        if self.transport_failed {
            return Err(WireError::Unavailable);
        }
        Ok(event)
    }

    /// Polls the live TLS `Channels` non-blockingly, routing `RWVD` video datagrams,
    /// `RWBN` video and file negotiation replies, and `RWFT` bidirectional file transfer
    /// records, and immediately triggers [`Self::handle_connection_lost_with_hook`] if the peer
    /// closed the socket or a fatal transport sync error occurred (B1 + H2).
    #[cfg(test)]
    pub fn poll_channels_or_teardown<S: WindowedWorkVideoSink>(
        &mut self,
        sink: &mut S,
    ) -> Result<Option<ChannelEvent>, TeardownReport> {
        self.poll_channels_or_teardown_with_hook(sink, |_| {})
    }

    /// Like [`Self::poll_channels_or_teardown`], invoking `before_destroy` STRICTLY BEFORE
    /// any window/SDL renderer is destroyed on transport loss OR video topology removal (H1).
    pub fn poll_channels_or_teardown_with_hook<S: WindowedWorkVideoSink>(
        &mut self,
        sink: &mut S,
        mut before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> Result<Option<ChannelEvent>, TeardownReport> {
        if self.transport_failed {
            return Err(self.handle_connection_lost_with_hook(sink, &mut before_destroy));
        }
        match self.poll_channels() {
            Ok(event) => {
                if let Some(ChannelEvent::Other(ref bytes)) = event {
                    if bytes.starts_with(RWVD_MAGIC) {
                        let _ = self.ingest_rwvd_record(bytes, sink);
                    } else if bytes.starts_with(b"RWBN") && self.pending_video.is_some() {
                        let _ = self.handle_video_negotiation_reply_with_hook(
                            bytes,
                            sink,
                            &mut before_destroy,
                        );
                    } else if bytes.starts_with(b"RWBN") && self.pending_file.is_some() {
                        self.handle_file_negotiation_reply(bytes);
                    } else if bytes.starts_with(b"RWFT") {
                        self.handle_rwft_record(bytes);
                    }
                }
                let _ = self.drain_decoded_video(sink);
                self.flush_pending_file_cancels();
                self.reconcile_channels();
                self.pump_file_transfers();
                if self.transport_failed {
                    return Err(self.handle_connection_lost_with_hook(sink, &mut before_destroy));
                }
                Ok(event)
            }
            Err(_) => Err(self.handle_connection_lost_with_hook(sink, &mut before_destroy)),
        }
    }

    /// Drains all currently queued fresh 5 ms playback PCM blocks into `audio_sink`,
    /// or flushes and stops `audio_sink` immediately if playback consent is inactive.
    pub fn drain_audio_to_sink<A: WorkAudioSink + ?Sized>(
        &mut self,
        now: Instant,
        audio_sink: &mut A,
    ) -> usize {
        self.media_audio.drain_playback_to_sink(now, audio_sink)
    }

    /// Captures fresh 5 ms 48 kHz mono PCM frames from `mic_source` and sends them
    /// over the live TLS microphone route when `capabilities.microphone` and
    /// `PeripheralClass::Microphone` are active. Immediately flushes, zeroizes, and
    /// stops `mic_source` when microphone consent, capability, mute, or send fails (H6).
    pub fn pump_microphone_from_source<M: WorkMicSource + ?Sized>(
        &mut self,
        mic_source: &mut M,
    ) -> usize {
        let route_allowed = self.is_active()
            && !self.soft_suspended
            && self.endpoint.role == Role::Control
            && self.mic_granted
            && self.capabilities.microphone
            && self.routes.microphone.is_some();
        if !route_allowed {
            self.media_audio.set_mic_enabled(false);
            self.media_audio.wipe_mic_buffers();
            mic_source.flush_and_stop();
            return 0;
        }
        // H6: While locally muted, wipe buffers and stop capture WITHOUT clearing `mic_enabled`
        // so `mute -> poll -> unmute` resumes live microphone capture cleanly!
        if self.media_audio.mic_muted() {
            self.media_audio.wipe_mic_buffers();
            mic_source.set_muted(true);
            mic_source.flush_and_stop();
            return 0;
        }
        if !self.media_audio.mic_enabled() {
            self.media_audio.set_mic_enabled(true);
        }
        let blocks = self.media_audio.drain_mic_from_source(mic_source);
        let mut sent = 0usize;
        for block in blocks {
            if self.send_microphone_block(block).is_ok() {
                sent += 1;
            } else {
                self.media_audio.wipe_mic_buffers();
                mic_source.flush_and_stop();
                break;
            }
        }
        sent
    }

    /// Records an external OS clipboard update observed on the SDL event loop at the exact
    /// moment it arrives, discarding any older staged inbound clipboard payload even in
    /// receive-only mode (`access.write == false`) so a newer local copy is never clobbered (H5).
    pub fn note_external_local_clipboard_change<C: WorkClipboardBackend + ?Sized>(
        &mut self,
        backend: &C,
    ) {
        self.last_observed_local_clipboard_seq = backend.local_change_seq();
        self.media_clipboard.note_local_clipboard_change();
        self.local_outbound_sync_pending = true;
    }

    /// Synchronizes local OS clipboard and inbound remote clipboard pastes (H5):
    /// tracks local clipboard ordering even in receive-only mode (`access.write == false`)
    /// so a stale inbound update arriving before a newer local copy can NEVER overwrite
    /// the user's newer local clipboard, and reads/sends outbound changes first when
    /// `access.write` is active.
    pub fn sync_clipboard_with_os<C: WorkClipboardBackend + ?Sized>(
        &mut self,
        backend: &mut C,
        local_changed: bool,
    ) {
        let backend_seq = backend.local_change_seq();
        if local_changed || backend_seq != self.last_observed_local_clipboard_seq {
            self.last_observed_local_clipboard_seq = backend_seq;
            self.media_clipboard.note_local_clipboard_change();
            self.local_outbound_sync_pending = true;
        }
        let pending_outbound = std::mem::take(&mut self.local_outbound_sync_pending);
        if self.os_clipboard_sync_write
            && pending_outbound
            && self.media_clipboard.access().write
            && self.routes.clipboard.is_some()
            && let Ok(Some(payload)) = self.media_clipboard.read_outbound_from_os(backend)
        {
            if self.send_clipboard_copy(payload.clone()).is_ok() {
                self.media_clipboard.note_outbound_payload_synced(&payload);
            }
            self.flush_interleaved_clipboard();
            return;
        }
        if self.os_clipboard_sync_read {
            let _ = self.media_clipboard.publish_inbound_to_os(backend);
        } else {
            self.media_clipboard.discard_pending_inbound();
        }
        self.flush_interleaved_clipboard();
    }

    /// Sets whether automatic local OS clipboard text/image sync is allowed in each
    /// direction. Explicit clipboard-file uploads never read or publish the OS clipboard while
    /// these are false, even when the clipboard route is negotiated with file write access.
    pub fn set_os_clipboard_sync(&mut self, read: bool, write: bool) {
        self.os_clipboard_sync_read = read;
        self.os_clipboard_sync_write = write;
        if !write {
            self.local_outbound_sync_pending = false;
        }
        if !read {
            self.media_clipboard.discard_pending_inbound();
        }
    }

    /// True while a clipboard file upload is pending negotiation or actively transferring.
    pub fn has_clipboard_file_upload_activity(&self) -> bool {
        self.file_transfers.values().any(|managed| {
            managed.origin == TransferOrigin::ClipboardUpload
                && matches!(
                    managed.status,
                    TransferStatus::AwaitingConsent
                        | TransferStatus::InProgress
                        | TransferStatus::PausedResumable
                        | TransferStatus::VerifyingIntegrity
                )
        }) || self.pending_file.as_ref().is_some_and(|pending| {
            self.file_transfers
                .get(&pending.transfer_id())
                .is_some_and(|managed| managed.origin == TransferOrigin::ClipboardUpload)
        })
    }

    /// Tears down clipboard buffers and clears the local OS clipboard ONLY if
    /// Nightjar still owns the active OS clipboard selection (H5).
    pub fn teardown_os_clipboard<C: WorkClipboardBackend + ?Sized>(&mut self, backend: &mut C) {
        self.media_clipboard.teardown_with_backend(backend);
    }

    /// Advances an in-flight interleaved outbound clipboard copy on the TLS channel.
    pub fn flush_interleaved_clipboard(&mut self) {
        if let (Some(channels), Some(route)) =
            (self.channels.as_mut(), self.routes.clipboard.as_ref())
            && route.interleaved()
        {
            let _ = channels.flush_clipboard(&mut self.controller, route);
        }
    }

    /// Updates local clipboard grants on `WorkClipboardAdapter` and negotiates or
    /// immediately retires and renegotiates the live TLS clipboard route whenever
    /// EITHER read or write (or file offer) permissions change or are reduced (H5).
    pub fn sync_clipboard_grant(&mut self, access: ClipboardAccess) {
        let access = if self.endpoint.role == Role::Control {
            access
        } else {
            ClipboardAccess::default()
        };
        let interleaved = self.capabilities.clipboard_image;
        let any_direction = access.read || access.write;
        self.clipboard_grants = Some(access);
        self.desired.clipboard = any_direction.then_some((access, interleaved));
        self.cancel_grant_revoked_transfers(
            self.files_read_granted,
            self.files_write_granted,
            Some(access),
        );

        let must_retire = !any_direction
            || (self.routes.clipboard.is_some()
                && (self.confirmed_clipboard_access != Some(access)
                    || self
                        .routes
                        .clipboard
                        .as_ref()
                        .is_some_and(|r| r.interleaved() != interleaved)));
        if must_retire {
            self.controller.stop_clipboard();
            self.routes.clipboard = None;
            self.confirmed_clipboard_access = None;
            self.media_clipboard.teardown();
            // `sync_channels` immediately retires `Active::Clipboard` and drops any queued
            // interleaved fragments on `Channels` before sending `RWST`.
            self.sync_channels();
        }
        self.media_clipboard.set_access(access);
        if any_direction {
            self.reconcile_channels();
        }
    }

    // -----------------------------------------------------------------------
    // Bidirectional resumable file transfers (RWBN kind 11, 7, 8 + RWFT)
    // -----------------------------------------------------------------------

    fn alloc_transfer_id(&mut self) -> u64 {
        let id = self.next_transfer_id.max(1);
        self.next_transfer_id = id.saturating_add(1);
        id
    }

    /// Drops a pending negotiation (closing its open staging handle first), then
    /// removes any uncommitted private staging path and releases its reservation.
    /// A resume's previous stream id is retained for authenticated cancellation.
    fn abort_pending_file(&mut self, detail: &'static str) {
        let Some(pending) = self.pending_file.take() else {
            return;
        };
        let transfer_id = pending.transfer_id();
        let previous_stream = pending.previous_stream();
        drop(pending);
        if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
            if managed.status == TransferStatus::InProgress {
                managed.status = TransferStatus::FailedIntegrity;
                managed.detail = Some(detail.to_owned());
            }
            managed.stream_id = None;
            managed.discard_uncommitted_staging();
        }
        if self.active_transfer_id == Some(transfer_id) {
            self.active_transfer_id = None;
        }
        if let Some(stream) = previous_stream {
            self.queue_pending_file_cancel(stream);
        }
    }

    fn cleanup_cancelled_pending(&mut self, transfer_id: u64) {
        if self.active_transfer_id == Some(transfer_id) {
            self.active_transfer_id = None;
        }
        if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
            managed.discard_uncommitted_staging();
        }
    }

    /// Projects all active, paused/resumable, and completed transfers into UI models.
    pub fn file_transfer_snapshots(&self) -> Vec<WorkFileTransfer> {
        self.file_transfers
            .values()
            .map(ManagedFileTransfer::to_ui_model)
            .collect()
    }

    /// Starts a direct shared-folder download over `RWBN` kind `11` using the exact
    /// Wave 19A host convention (`source_id = entry_id`, `destination_id = entry_id`,
    /// plus `share`, `version`, `size`, `sha256`, `policy_revision` from `Stat`).
    /// Enforces strict single-active-transfer serialization per controller transport (H4).
    pub fn start_direct_download(
        &mut self,
        share_id: u64,
        stat: &FileEntrySummary,
        policy_revision: u64,
        dest_dir: Option<PathBuf>,
    ) -> Result<u64, String> {
        self.ensure_file_transfer_slot_available()?;
        let wire_file = direct_download_file(share_id, stat)?;
        let transfer_id = self.alloc_transfer_id();
        let (staging_path, handle, reservation) =
            create_private_staging_file(transfer_id, wire_file.size)?;
        let pending = PendingFile::new(self.controller.session(), self.stamp, wire_file, handle)
            .map_err(|_| {
                remove_staging_file(&staging_path);
                en("Could not bind local download consent.").to_owned()
            })?;
        let Some(channels) = self.channels.as_mut() else {
            drop(pending);
            remove_staging_file(&staging_path);
            drop(reservation);
            return Err(en("Workstation transport is not connected.").to_owned());
        };
        let pending_direct = channels
            .begin_direct_file(&mut self.controller, pending, policy_revision)
            .map_err(|_| {
                remove_staging_file(&staging_path);
                en("Direct download negotiation was refused.").to_owned()
            })?;
        self.active_transfer_id = Some(transfer_id);
        self.pending_file = Some(PendingFileNegotiation::Direct {
            transfer_id,
            pending: pending_direct,
            cancelled: false,
        });
        self.file_transfers.insert(
            transfer_id,
            ManagedFileTransfer {
                transfer_id,
                display_name: stat.name.clone(),
                origin: TransferOrigin::DirectDownload,
                wire_file,
                transfer: None,
                stream_id: None,
                staging_path: Some(staging_path),
                staging_reservation: Some(reservation),
                download_dest_dir: dest_dir,
                status: TransferStatus::InProgress,
                bytes_done: 0,
                bytes_total: wire_file.size,
                awaiting_ack: false,
                awaiting_commit: false,
                publishing_in_background: false,
                pending_download_ack: None,
                user_paused: false,
                requires_fresh_consent: false,
                integrity_verified: false,
                detail: Some(en("Negotiating direct download…").to_owned()),
            },
        );
        Ok(transfer_id)
    }

    /// Starts a direct shared-folder upload over `RWBN` kind `11` using the exact
    /// Wave 19A host convention (`PreparedUpload` reservation IDs) and an already-open,
    /// pre-hashed `FsFile` handle (B2 + H4 + M3).
    pub fn start_direct_upload(
        &mut self,
        prep: &PreparedUpload,
        display_name: String,
        handle: FsFile,
        size: u64,
        sha256: [u8; 32],
    ) -> Result<u64, String> {
        self.ensure_file_transfer_slot_available()?;
        let wire_file = direct_upload_file(prep, size, sha256)?;
        let transfer_id = self.alloc_transfer_id();
        let pending = PendingFile::new(self.controller.session(), self.stamp, wire_file, handle)
            .map_err(|_| en("Could not bind local upload consent.").to_owned())?;
        let Some(channels) = self.channels.as_mut() else {
            return Err(en("Workstation transport is not connected.").to_owned());
        };
        let pending_direct = channels
            .begin_direct_file(&mut self.controller, pending, prep.policy_revision)
            .map_err(|_| en("Direct upload negotiation was refused.").to_owned())?;
        self.active_transfer_id = Some(transfer_id);
        self.pending_file = Some(PendingFileNegotiation::Direct {
            transfer_id,
            pending: pending_direct,
            cancelled: false,
        });
        self.file_transfers.insert(
            transfer_id,
            ManagedFileTransfer {
                transfer_id,
                display_name,
                origin: TransferOrigin::DirectUpload,
                wire_file,
                transfer: None,
                stream_id: None,
                staging_path: None,
                staging_reservation: None,
                download_dest_dir: None,
                status: TransferStatus::InProgress,
                bytes_done: 0,
                bytes_total: wire_file.size,
                awaiting_ack: false,
                awaiting_commit: false,
                publishing_in_background: false,
                pending_download_ack: None,
                user_paused: false,
                requires_fresh_consent: false,
                integrity_verified: false,
                detail: Some(en("Negotiating direct upload…").to_owned()),
            },
        );
        Ok(transfer_id)
    }

    /// Starts a clipboard file-offer download over `RWBN` kind `7` using Wave 19A
    /// convention #3 (`destination_id = entry.source`) under single-active-transfer
    /// serialization (H4).
    pub fn start_clipboard_download(
        &mut self,
        offer: &PendingFileOffer,
        dest_dir: Option<PathBuf>,
    ) -> Result<u64, String> {
        self.ensure_file_transfer_slot_available()?;
        if !self.clipboard_file_download_ready() {
            return Err(en(
                "To receive clipboard files, connect with Clipboard read and Files read enabled.",
            )
            .to_owned());
        }
        let entry = FileEntry {
            share: offer.share,
            source: offer.source,
            version: offer.version,
            size: offer.size,
            sha256: offer.sha256,
            name: offer.name.clone(),
        };
        let wire_file = clipboard_download_file(&entry)?;
        let transfer_id = self.alloc_transfer_id();
        let (staging_path, handle, reservation) =
            create_private_staging_file(transfer_id, wire_file.size)?;
        let pending = PendingFile::new(self.controller.session(), self.stamp, wire_file, handle)
            .map_err(|_| {
                remove_staging_file(&staging_path);
                en("Could not bind clipboard download consent.").to_owned()
            })?;
        let Some(channels) = self.channels.as_mut() else {
            drop(pending);
            remove_staging_file(&staging_path);
            drop(reservation);
            return Err(en("Workstation transport is not connected.").to_owned());
        };
        let (negotiation, bytes) = pending
            .negotiate(
                self.controller.session(),
                channels
                    .transport()
                    .binding()
                    .map_err(|_| en("Workstation TLS binding is unavailable.").to_owned())?,
            )
            .map_err(|_| {
                remove_staging_file(&staging_path);
                en("Clipboard download negotiation failed.").to_owned()
            })?;
        if channels.transport().send(&bytes).is_err() {
            self.transport_failed = true;
            drop(negotiation);
            remove_staging_file(&staging_path);
            drop(reservation);
            let msg = en("Failed sending clipboard download negotiation.").to_owned();
            self.media_clipboard.set_file_offer_state(
                offer.offer_id,
                FileOfferState::Failed {
                    detail: msg.clone(),
                },
            );
            return Err(msg);
        }
        // H8: Keep offer in explicit `Negotiating` state until the host confirms `RWBN` kind 7!
        self.media_clipboard
            .set_file_offer_state(offer.offer_id, FileOfferState::Negotiating);
        self.active_transfer_id = Some(transfer_id);
        self.pending_file = Some(PendingFileNegotiation::Clipboard {
            transfer_id,
            offer_id: Some(offer.offer_id),
            negotiation,
            cancelled: false,
        });
        self.file_transfers.insert(
            transfer_id,
            ManagedFileTransfer {
                transfer_id,
                display_name: offer.name.clone(),
                origin: TransferOrigin::ClipboardDownload,
                wire_file,
                transfer: None,
                stream_id: None,
                staging_path: Some(staging_path),
                staging_reservation: Some(reservation),
                download_dest_dir: dest_dir,
                status: TransferStatus::InProgress,
                bytes_done: 0,
                bytes_total: wire_file.size,
                awaiting_ack: false,
                awaiting_commit: false,
                publishing_in_background: false,
                pending_download_ack: None,
                user_paused: false,
                requires_fresh_consent: false,
                integrity_verified: false,
                detail: Some(en("Negotiating clipboard file download…").to_owned()),
            },
        );
        Ok(transfer_id)
    }

    /// Announces one explicitly user-selected local file over the active granted clipboard
    /// route (`RWCB` `Files`) and waits for any interleaved clipboard flush to complete before a
    /// synchronous `RWBN` negotiation can be written. Never reads the OS clipboard.
    fn announce_clipboard_file_offer(&mut self, entry: &FileEntry) -> Result<(), String> {
        if entry.share == 0 || entry.source == 0 || entry.version == 0 || entry.name.is_empty() {
            return Err(en("Clipboard upload selection failed wire validation.").to_owned());
        }
        let offer = PendingFileOffer {
            offer_id: 0,
            share: entry.share,
            source: entry.source,
            version: entry.version,
            size: entry.size,
            sha256: entry.sha256,
            name: entry.name.clone(),
            accepted: false,
            state: FileOfferState::Pending,
        };
        self.send_clipboard_copy(DesktopClipboardPayload::FileOffers(vec![offer]))
            .map_err(|_| en("Could not send the file offer to the PC.").to_owned())?;
        if self
            .routes
            .clipboard
            .as_ref()
            .is_some_and(|route| route.interleaved())
        {
            let mut completed = false;
            for _ in 0..256 {
                let Some(channels) = self.channels.as_mut() else {
                    return Err(en("Workstation transport is not connected.").to_owned());
                };
                let Some(route) = self.routes.clipboard.as_ref() else {
                    return Err(en(
                        "The workstation clipboard is unavailable. Reconnect and try again.",
                    )
                    .to_owned());
                };
                match channels.flush_clipboard(&mut self.controller, route) {
                    Ok(true) => {
                        completed = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => {
                        return Err(en("Could not send the file offer to the PC.").to_owned());
                    }
                }
            }
            if !completed {
                return Err(en("The workstation clipboard is busy. Try again.").to_owned());
            }
        }
        Ok(())
    }

    /// Starts a clipboard file upload over `RWBN` kind `7` using Wave 19A
    /// convention #4 (`destination_id = 1`, private Workstation downloads folder)
    /// from an already-open, user-selected local file handle (H4 + H8).
    pub fn start_clipboard_upload(
        &mut self,
        entry: &FileEntry,
        handle: FsFile,
    ) -> Result<u64, String> {
        self.ensure_file_transfer_slot_available()?;
        if !self.clipboard_file_upload_ready() {
            return Err(en(
                "To send clipboard files, connect with Clipboard write and Files write enabled.",
            )
            .to_owned());
        }
        let wire_file = clipboard_upload_file(entry)?;
        let transfer_id = self.alloc_transfer_id();
        let pending = PendingFile::new(self.controller.session(), self.stamp, wire_file, handle)
            .map_err(|_| en("Could not bind clipboard upload consent.").to_owned())?;
        if self.channels.is_none() {
            return Err(en("Workstation transport is not connected.").to_owned());
        }
        if self
            .channels
            .as_mut()
            .is_some_and(|channels| channels.transport().binding().is_err())
        {
            return Err(en("Workstation TLS binding is unavailable.").to_owned());
        }
        // Announce only after PendingFile validation and before negotiate() takes the RWBN
        // sequence, so a failed announcement leaves the same transport's next bind usable.
        self.announce_clipboard_file_offer(entry)?;
        let (negotiation, bytes) = {
            let Some(channels) = self.channels.as_mut() else {
                return Err(en("Workstation transport is not connected.").to_owned());
            };
            pending
                .negotiate(
                    self.controller.session(),
                    channels
                        .transport()
                        .binding()
                        .map_err(|_| en("Workstation TLS binding is unavailable.").to_owned())?,
                )
                .map_err(|_| en("Clipboard upload negotiation failed.").to_owned())?
        };
        let Some(channels) = self.channels.as_mut() else {
            return Err(en("Workstation transport is not connected.").to_owned());
        };
        if channels.transport().send(&bytes).is_err() {
            self.transport_failed = true;
            return Err(en("Failed sending clipboard upload negotiation.").to_owned());
        }
        self.active_transfer_id = Some(transfer_id);
        self.pending_file = Some(PendingFileNegotiation::Clipboard {
            transfer_id,
            offer_id: None,
            negotiation,
            cancelled: false,
        });
        self.file_transfers.insert(
            transfer_id,
            ManagedFileTransfer {
                transfer_id,
                display_name: entry.name.clone(),
                origin: TransferOrigin::ClipboardUpload,
                wire_file,
                transfer: None,
                stream_id: None,
                staging_path: None,
                staging_reservation: None,
                download_dest_dir: None,
                status: TransferStatus::InProgress,
                bytes_done: 0,
                bytes_total: wire_file.size,
                awaiting_ack: false,
                awaiting_commit: false,
                publishing_in_background: false,
                pending_download_ack: None,
                user_paused: false,
                requires_fresh_consent: false,
                integrity_verified: false,
                detail: Some(en("Negotiating clipboard file upload…").to_owned()),
            },
        );
        Ok(transfer_id)
    }

    fn ensure_file_transfer_slot_available(&mut self) -> Result<(), String> {
        if !self.is_active() || self.endpoint.role != Role::Control {
            return Err(
                en("An active controller attachment is required for file transfers.").to_owned(),
            );
        }
        self.flush_pending_file_cancels();
        if self.needs_transport_reset
            || self.pending_file_cancels_overflowed
            || (self.capabilities.file_cancel && !self.pending_file_cancels.is_empty())
        {
            return Err(
                en("Previous file transfer was cancelled mid-flight; reattach before starting another transfer.")
                    .to_owned(),
            );
        }
        if self.has_active_file_transfer() {
            return Err(
                en("Another file transfer is already active on this connection.").to_owned(),
            );
        }
        if self.has_in_flight_rwbn() {
            return Err(
                en("Another workstation channel negotiation is still in flight.").to_owned(),
            );
        }
        Ok(())
    }

    /// Locally pauses an in-progress transfer at a protocol-safe boundary without
    /// discarding staged bytes or dropping outstanding `Ack`/`Commit` replies (H4).
    pub fn pause_file_transfer(&mut self, transfer_id: u64) -> bool {
        let Some(managed) = self.file_transfers.get_mut(&transfer_id) else {
            return false;
        };
        if managed.status != TransferStatus::InProgress {
            return false;
        }
        managed.user_paused = true;
        managed.status = TransferStatus::PausedResumable;
        managed.detail = Some(en("Paused locally.").to_owned());
        true
    }

    /// Resumes either a locally paused active transfer or an interrupted post-reconnect
    /// transfer over `RWBN` kind `8` (`Transfer::resume` + `Channels::begin_resume_file`),
    /// enforcing fresh consent, controller role, live grants, capabilities, and
    /// single-active-transfer serialization (B3 + H4).
    pub fn resume_file_transfer(
        &mut self,
        transfer_id: u64,
        fresh_consent: bool,
    ) -> Result<(), String> {
        if !self.is_active() || self.endpoint.role != Role::Control {
            return Err(
                en("An active controller attachment is required to resume transfers.").to_owned(),
            );
        }
        let (direction, origin, is_local_pause, is_pending_pause, requires_fresh) = {
            let Some(managed) = self.file_transfers.get(&transfer_id) else {
                return Err(en("Transfer not found.").to_owned());
            };
            let pending_matches = self
                .pending_file
                .as_ref()
                .is_some_and(|pending| pending.transfer_id() == transfer_id);
            let pause_clear = managed.user_paused && !managed.requires_fresh_consent;
            (
                managed.wire_file.direction,
                managed.origin,
                pause_clear && managed.transfer.is_some(),
                pause_clear && pending_matches,
                managed.requires_fresh_consent,
            )
        };
        if requires_fresh && !fresh_consent {
            return Err(
                en("Explicit confirmation is required before resuming after reconnect.").to_owned(),
            );
        }
        // Transfer::resume consumes its handle. A click before the first owner
        // frame must leave the paused handle available for a later confirmation.
        if requires_fresh && !self.has_presented_frame {
            return Err(en("Wait for video to resume before continuing the transfer.").to_owned());
        }
        match direction {
            FileDirection::Download => {
                if origin == TransferOrigin::ClipboardDownload {
                    let access = self.media_clipboard.access();
                    if self.endpoint.role != Role::Control
                        || !self.files_read_granted
                        || !access.read
                        || !access.files_read
                        || !self.clipboard_file_download_ready()
                    {
                        return Err(en(
                            "To receive clipboard files, connect with Clipboard read and Files read enabled.",
                        )
                        .to_owned());
                    }
                } else {
                    if !self.files_read_granted {
                        return Err(
                            en("Files read grant is required to resume downloads.").to_owned()
                        );
                    }
                    if origin == TransferOrigin::DirectDownload && !self.capabilities.files_download
                    {
                        return Err(
                            en("Host no longer advertises direct file downloads.").to_owned()
                        );
                    }
                }
            }
            FileDirection::Upload => {
                if origin == TransferOrigin::ClipboardUpload {
                    let access = self.media_clipboard.access();
                    if self.endpoint.role != Role::Control
                        || !self.files_write_granted
                        || !access.write
                        || !access.files_write
                        || !self.clipboard_file_upload_ready()
                    {
                        return Err(en(
                            "To send clipboard files, connect with Clipboard write and Files write enabled.",
                        )
                        .to_owned());
                    }
                } else if !self.files_write_granted {
                    return Err(en("Files write grant is required to resume uploads.").to_owned());
                }
            }
        }

        if is_local_pause || is_pending_pause {
            if self.active_transfer_id != Some(transfer_id) {
                return Err(en("Paused transfer is no longer the active wire transfer.").to_owned());
            }
            if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
                managed.user_paused = false;
                managed.status = TransferStatus::InProgress;
                managed.detail = Some(
                    if is_pending_pause {
                        en("Resuming…")
                    } else {
                        en("Resumed.")
                    }
                    .to_owned(),
                );
            }
            if !is_pending_pause {
                self.pump_file_transfers();
            }
            return Ok(());
        }

        if self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|managed| managed.transfer.is_none())
        {
            return Err(en("This transfer can no longer be resumed.").to_owned());
        }
        self.ensure_file_transfer_slot_available()?;
        let (transfer, previous_stream) = {
            let Some(managed) = self.file_transfers.get_mut(&transfer_id) else {
                return Err(en("Transfer not found.").to_owned());
            };
            let previous_stream = managed
                .stream_id
                .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream));
            let Some(transfer) = managed.transfer.take() else {
                return Err(en("This transfer can no longer be resumed.").to_owned());
            };
            managed.stream_id = previous_stream;
            (transfer, previous_stream)
        };
        let pending = match transfer.resume(self.controller.session(), self.stamp) {
            Ok(p) => p,
            Err(_) => {
                let msg = en("Resume consent was refused.").to_owned();
                self.fail_resumed_transfer(transfer_id, previous_stream, msg.clone());
                return Err(msg);
            }
        };
        let begin_result = match self.channels.as_mut() {
            Some(channels) => channels
                .begin_resume_file(&mut self.controller, pending)
                .map_err(|_| en("Resume negotiation was refused.").to_owned()),
            None => {
                drop(pending);
                Err(en("Workstation transport is not connected.").to_owned())
            }
        };
        let pending_direct = match begin_result {
            Ok(pending_direct) => pending_direct,
            Err(msg) => {
                self.fail_resumed_transfer(transfer_id, previous_stream, msg.clone());
                return Err(msg);
            }
        };
        let Some(managed) = self.file_transfers.get_mut(&transfer_id) else {
            return Err(en("Transfer not found.").to_owned());
        };
        managed.status = TransferStatus::InProgress;
        managed.requires_fresh_consent = false;
        managed.user_paused = false;
        managed.awaiting_ack = false;
        managed.awaiting_commit = false;
        managed.pending_download_ack = None;
        managed.detail = Some(en("Resuming from verified offset…").to_owned());
        self.active_transfer_id = Some(transfer_id);
        self.pending_file = Some(PendingFileNegotiation::Resume {
            transfer_id,
            pending: pending_direct,
            previous_stream,
            cancelled: false,
        });
        Ok(())
    }

    /// Fails a resume attempt after its handle was consumed, clearing the active
    /// wire slot, dropping the reservation, removing any uncommitted staging
    /// file, and retiring the host's previous paused stream with RWFC when possible
    /// so a failed transfer is visible and never leaves a stranded host job.
    fn fail_resumed_transfer(
        &mut self,
        transfer_id: u64,
        previous_stream: Option<[u8; 16]>,
        detail: String,
    ) {
        if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
            managed.fail_resume(detail);
        }
        if self.active_transfer_id == Some(transfer_id) {
            self.active_transfer_id = None;
        }
        self.retire_stream_or_reset(previous_stream);
    }

    /// Cancels a file transfer immediately and removes any uncommitted staging file.
    /// - H4 (pending negotiation): if `RWBN` kind 7/8/11 is STILL in flight on the wire,
    ///   marks it cancelled while KEEPING `pending_file` and `active_transfer_id` reserved
    ///   until the host's `RWBN` reply arrives, preventing an overlapping second transfer!
    /// - For an accepted binding, send an ordered cancellation before advancing
    ///   the queue. An older host needs a transport reset for an active binding.
    pub fn cancel_file_transfer(&mut self, transfer_id: u64) -> bool {
        if let Some(pending) = self.pending_file.as_mut()
            && pending.transfer_id() == transfer_id
        {
            pending.mark_cancelled();
            if let Some(offer_id) = pending.clipboard_offer_id() {
                self.media_clipboard
                    .set_file_offer_state(offer_id, FileOfferState::Pending);
            }
            if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
                managed.mark_pending_cancelled();
                return true;
            }
            return false;
        }
        let was_wire_active = self.active_transfer_id == Some(transfer_id);
        if self.active_transfer_id == Some(transfer_id) {
            self.active_transfer_id = None;
        }
        // M3: Discard any queued background publish for this transfer, cleaning up the open
        // handle + staging path BEFORE dropping its staging budget reservation.
        let mut remaining = Vec::with_capacity(self.pending_download_publishes.len());
        for job in self.pending_download_publishes.drain(..) {
            if job.transfer_id == transfer_id {
                cleanup_verified_staging_handle(Some(job.handle), Some(&job.staging_path));
                drop(job.staging_reservation);
            } else {
                remaining.push(job);
            }
        }
        self.pending_download_publishes = remaining;
        let Some(managed) = self.file_transfers.get_mut(&transfer_id) else {
            return false;
        };
        let stream = managed
            .stream_id
            .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream));
        let had_host_job = stream.is_some()
            || (was_wire_active && (managed.transfer.is_some() || managed.awaiting_commit));
        managed.cancel();
        if had_host_job {
            if stream.is_some() {
                self.retire_stream_or_reset(stream);
            } else if !self.transport_failed {
                self.needs_transport_reset = true;
            }
        }
        true
    }

    /// Applies the background `WorkFilesWorker` atomic publication result for a
    /// verified download (B4 + M3).
    pub fn complete_download_publish(&mut self, transfer_id: u64, result: Result<PathBuf, String>) {
        let Some(managed) = self.file_transfers.get_mut(&transfer_id) else {
            return;
        };
        managed.publishing_in_background = false;
        if managed.status == TransferStatus::Cancelled {
            if let Ok(published_path) = result {
                // B4: Close the tiny race where worker finished renaming right as Cancel ran.
                remove_staging_file(&published_path);
            }
            return;
        }
        match result {
            Ok(_) => {
                managed.integrity_verified = true;
                managed.status = TransferStatus::CompletedVerified;
                managed.detail = Some(en("SHA-256 verified and saved to Downloads.").to_owned());
            }
            Err(err) => {
                managed.integrity_verified = false;
                managed.status = TransferStatus::FailedIntegrity;
                managed.detail = Some(err);
            }
        }
    }

    fn handle_file_negotiation_reply(&mut self, reply: &[u8]) {
        let Some(pending) = self.pending_file.take() else {
            return;
        };
        let transfer_id = pending.transfer_id();
        let was_cancelled = pending.is_cancelled();
        let offer_id = pending.clipboard_offer_id();
        let previous_stream = pending.previous_stream();
        let had_channels = self.channels.is_some();

        if was_cancelled && self.capabilities.file_cancel {
            let negotiation = match pending {
                PendingFileNegotiation::Direct { pending, .. }
                | PendingFileNegotiation::Resume { pending, .. } => pending.into_negotiation(),
                PendingFileNegotiation::Clipboard { negotiation, .. } => negotiation,
            };
            let result = match self.channels.as_mut() {
                Some(channels) => {
                    channels.cancel_pending_file(&mut self.controller, negotiation, reply)
                }
                None => {
                    drop(negotiation);
                    Err(WireError::Unavailable)
                }
            };
            let lost = self.file_transport_lost();
            if result.is_err() {
                if had_channels && lost {
                    self.transport_failed = true;
                } else {
                    self.needs_transport_reset = true;
                }
            } else if had_channels && lost {
                self.transport_failed = true;
            }
            self.cleanup_cancelled_pending(transfer_id);
            if let Some(stream) = previous_stream {
                self.retire_stream_or_reset(Some(stream));
            }
            return;
        }

        let result = match self.channels.as_mut() {
            Some(channels) => match pending {
                PendingFileNegotiation::Direct { pending, .. } => {
                    channels.finish_direct_file(&mut self.controller, pending, reply)
                }
                PendingFileNegotiation::Resume { pending, .. } => {
                    channels.finish_resume_file(&mut self.controller, pending, reply)
                }
                PendingFileNegotiation::Clipboard { negotiation, .. } => {
                    channels.finish_clipboard_file(&mut self.controller, negotiation, reply)
                }
            },
            None => {
                drop(pending);
                Err(work_files::Error::Unavailable)
            }
        };
        let lost = self.file_transport_lost();
        if had_channels && lost {
            self.transport_failed = true;
        }
        // H4: If the user cancelled while `RWBN` was in flight, we kept the slot reserved until
        // this reply arrived so no second `RWBN` overlapped. Now release the slot cleanly:
        // - If host also rejected (`Err`), host never bound a transfer -> queue advances immediately!
        // - If host accepted (`Ok`), drop the live transfer and require transport reset so host
        //   and client never desync on a subsequent `RWBN`.
        if was_cancelled {
            if let Ok(transfer) = result {
                drop(transfer);
                if !self.transport_failed {
                    self.needs_transport_reset = true;
                }
            }
            self.cleanup_cancelled_pending(transfer_id);
            if let Some(stream) = previous_stream {
                self.retire_stream_or_reset(Some(stream));
            }
            return;
        }

        let mut keep_active = false;
        let mut retire_old = None;
        let mut offer_accepted = false;
        let mut offer_failed = false;
        match result {
            Ok(transfer) => {
                if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
                    managed.bytes_done = transfer.offset();
                    managed.stream_id = transfer.paired_stream();
                    managed.transfer = Some(transfer);
                    managed.requires_fresh_consent = false;
                    if managed.user_paused {
                        managed.status = TransferStatus::PausedResumable;
                        managed.detail = Some(en("Paused locally.").to_owned());
                    } else {
                        managed.status = TransferStatus::InProgress;
                        managed.detail = Some(en("Transfer active").to_owned());
                    }
                    keep_active = true;
                    offer_accepted = offer_id.is_some();
                } else {
                    drop(transfer);
                }
            }
            Err(err) => {
                if let Some(managed) = self.file_transfers.get_mut(&transfer_id) {
                    managed.transfer = None;
                    managed.stream_id = None;
                    managed.user_paused = false;
                    managed.status = TransferStatus::FailedIntegrity;
                    managed.detail =
                        Some(en("File channel negotiation was rejected by the host.").to_owned());
                    let _ = err;
                    managed.discard_uncommitted_staging();
                }
                offer_failed = offer_id.is_some();
                retire_old = previous_stream;
            }
        }
        if let Some(offer_id) = offer_id {
            if offer_accepted {
                // H8: Mark inbound clipboard file offer Accepted ONLY after host confirms `RWBN`!
                self.media_clipboard
                    .set_file_offer_state(offer_id, FileOfferState::Accepted);
            } else if offer_failed {
                // H8: Revert clipboard file offer to actionable Failed state (Retry & Decline + detail)!
                self.media_clipboard.set_file_offer_state(
                    offer_id,
                    FileOfferState::Failed {
                        detail: en("Host rejected the file offer negotiation.").to_owned(),
                    },
                );
            }
        }
        if !keep_active && self.active_transfer_id == Some(transfer_id) {
            self.active_transfer_id = None;
        }
        if let Some(stream) = retire_old {
            self.retire_stream_or_reset(Some(stream));
        }
    }

    fn handle_rwft_record(&mut self, record: &[u8]) {
        if let Some(stream) = self.handle_rwft_record_inner(record) {
            self.retire_stream_or_reset(Some(stream));
        }
    }

    fn handle_rwft_record_inner(&mut self, record: &[u8]) -> Option<[u8; 16]> {
        // H4: Bind incoming RWFT records STRICTLY to the single active transfer identity.
        let target_id = self.active_transfer_id?;
        let channels = self.channels.as_mut()?;
        let managed = match self.file_transfers.get_mut(&target_id) {
            Some(managed) => managed,
            None => {
                self.active_transfer_id = None;
                return None;
            }
        };
        let session = self.controller.session();

        // Always consume an awaited commit reply even if locally paused.
        if managed.awaiting_commit {
            let Some(transfer) = managed.transfer.take() else {
                self.active_transfer_id = None;
                return None;
            };
            match transfer.commit(session, record) {
                Ok(maybe_handle) => {
                    managed.awaiting_commit = false;
                    managed.stream_id = None;
                    self.active_transfer_id = None;
                    if managed.wire_file.direction == FileDirection::Download {
                        match (maybe_handle, managed.staging_path.take()) {
                            (Some(handle), Some(staging_path)) => {
                                // B4 + M3: Retain verified `FsFile` handle and hand off atomic
                                // fsync/re-hash/publish to `WorkFilesWorker` off the SDL event loop.
                                managed.publishing_in_background = true;
                                managed.status = TransferStatus::VerifyingIntegrity;
                                managed.detail =
                                    Some(en("Finalizing verified download…").to_owned());
                                self.pending_download_publishes
                                    .push(PendingDownloadPublish {
                                        transfer_id: target_id,
                                        handle,
                                        staging_path,
                                        staging_reservation: managed.staging_reservation.take(),
                                        expected_sha256: managed.wire_file.sha256,
                                        expected_size: managed.wire_file.size,
                                        display_name: managed.display_name.clone(),
                                        dest_dir: managed.download_dest_dir.clone(),
                                        #[cfg(test)]
                                        force_cross_fs: false,
                                        #[cfg(test)]
                                        on_chunk: None,
                                    });
                            }
                            (handle, staging_path) => {
                                cleanup_verified_staging_handle(handle, staging_path.as_deref());
                                managed.staging_reservation = None;
                                managed.integrity_verified = true;
                                managed.status = TransferStatus::CompletedVerified;
                                managed.detail = Some(en("SHA-256 verified.").to_owned());
                            }
                        }
                    } else {
                        managed.integrity_verified = true;
                        managed.status = TransferStatus::CompletedVerified;
                        managed.detail = Some(en("Upload verified and committed.").to_owned());
                    }
                }
                Err(error) => {
                    self.active_transfer_id = None;
                    managed.awaiting_commit = false;
                    managed.stream_id = None;
                    let (status, detail) = if error == work_files::Error::Publication {
                        (
                            TransferStatus::FailedPublication,
                            en(
                                "The host could not save this file. Check the destination and send it again.",
                            ),
                        )
                    } else {
                        (
                            TransferStatus::FailedIntegrity,
                            en("Integrity verification failed."),
                        )
                    };
                    managed.status = status;
                    managed.detail = Some(detail.to_owned());
                    managed.discard_uncommitted_staging();
                }
            }
            return None;
        }

        let Some(transfer) = managed.transfer.as_mut() else {
            self.active_transfer_id = None;
            return None;
        };
        match managed.wire_file.direction {
            FileDirection::Download => match transfer.download(session, record) {
                Ok(ack) => {
                    managed.bytes_done = transfer.offset();
                    if managed.user_paused {
                        // H4: Hold sending the next Ack until user resumes so host pauses cleanly.
                        managed.pending_download_ack = Some(ack);
                        return None;
                    }
                    if channels.transport().send(&ack).is_err() {
                        self.transport_failed = true;
                        managed.mark_disconnected_resumable();
                        return None;
                    }
                    if managed.bytes_done == managed.bytes_total {
                        let finish_result = transfer.finish(session);
                        match finish_result {
                            Ok(fin) => {
                                managed.awaiting_commit = true;
                                managed.status = TransferStatus::VerifyingIntegrity;
                                managed.detail = Some(en("Verifying SHA-256…").to_owned());
                                if channels.transport().send(&fin).is_err() {
                                    self.transport_failed = true;
                                    managed.mark_disconnected_resumable();
                                }
                            }
                            Err(_) => {
                                let stream = managed.stream_id.or_else(|| {
                                    managed.transfer.as_ref().and_then(Transfer::paired_stream)
                                });
                                self.active_transfer_id = None;
                                managed.transfer = None;
                                managed.stream_id = None;
                                managed.status = TransferStatus::FailedIntegrity;
                                managed.detail = Some(en("Integrity check failed.").to_owned());
                                managed.discard_uncommitted_staging();
                                return stream;
                            }
                        }
                    }
                }
                Err(_) => {
                    let stream = managed
                        .stream_id
                        .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream));
                    self.active_transfer_id = None;
                    managed.transfer = None;
                    managed.stream_id = None;
                    managed.status = TransferStatus::FailedIntegrity;
                    managed.detail = Some(en("Download chunk was rejected.").to_owned());
                    managed.discard_uncommitted_staging();
                    return stream;
                }
            },
            FileDirection::Upload => match transfer.acknowledge(session, record) {
                Ok(()) => {
                    // Always consume an in-flight upload ack even when paused locally (H4).
                    managed.awaiting_ack = false;
                    managed.bytes_done = transfer.offset();
                }
                Err(_) => {
                    let stream = managed
                        .stream_id
                        .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream));
                    self.active_transfer_id = None;
                    managed.transfer = None;
                    managed.stream_id = None;
                    managed.awaiting_ack = false;
                    managed.status = TransferStatus::FailedIntegrity;
                    managed.detail = Some(en("Upload acknowledgement was rejected.").to_owned());
                    managed.discard_uncommitted_staging();
                    return stream;
                }
            },
        }
        None
    }

    /// Advances the single active transfer (queued upload chunk, resumed download ack,
    /// or zero-byte finish) without overlapping multiple transfers on the wire (H4).
    pub fn pump_file_transfers(&mut self) {
        if let Some(stream) = self.pump_file_transfers_inner() {
            self.retire_stream_or_reset(Some(stream));
        }
    }

    fn pump_file_transfers_inner(&mut self) -> Option<[u8; 16]> {
        let target_id = self.active_transfer_id?;
        let channels = self.channels.as_mut()?;
        let managed = match self.file_transfers.get_mut(&target_id) {
            Some(managed) => managed,
            None => {
                self.active_transfer_id = None;
                return None;
            }
        };
        if managed.user_paused
            || managed.awaiting_ack
            || managed.awaiting_commit
            || managed.status != TransferStatus::InProgress
        {
            return None;
        }
        let session = self.controller.session();
        if let Some(ack) = managed.pending_download_ack.take()
            && channels.transport().send(&ack).is_err()
        {
            self.transport_failed = true;
            managed.mark_disconnected_resumable();
            return None;
        }
        let transfer = managed.transfer.as_mut()?;
        if managed.bytes_done == managed.bytes_total {
            let finish_result = transfer.finish(session);
            match finish_result {
                Ok(fin) => {
                    managed.awaiting_commit = true;
                    managed.status = TransferStatus::VerifyingIntegrity;
                    managed.detail = Some(en("Verifying SHA-256…").to_owned());
                    if channels.transport().send(&fin).is_err() {
                        self.transport_failed = true;
                        managed.mark_disconnected_resumable();
                    }
                }
                Err(_) => {
                    let stream = managed
                        .stream_id
                        .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream));
                    self.active_transfer_id = None;
                    managed.transfer = None;
                    managed.stream_id = None;
                    managed.status = TransferStatus::FailedIntegrity;
                    managed.detail = Some(en("Transfer finish check failed.").to_owned());
                    managed.discard_uncommitted_staging();
                    return stream;
                }
            }
            return None;
        }
        if managed.wire_file.direction == FileDirection::Upload {
            let upload_result = transfer.upload(session);
            match upload_result {
                Ok(chunk) => {
                    managed.awaiting_ack = true;
                    if channels.transport().send(&chunk).is_err() {
                        self.transport_failed = true;
                        managed.mark_disconnected_resumable();
                    }
                }
                Err(_) => {
                    let stream = managed
                        .stream_id
                        .or_else(|| managed.transfer.as_ref().and_then(Transfer::paired_stream));
                    self.active_transfer_id = None;
                    managed.transfer = None;
                    managed.stream_id = None;
                    managed.status = TransferStatus::FailedIntegrity;
                    managed.detail = Some(en("Reading the local upload file failed.").to_owned());
                    managed.discard_uncommitted_staging();
                    return stream;
                }
            }
        }
        None
    }

    /// Sends one captured 5 ms microphone [`Block`] over the live TLS audio route.
    pub fn send_microphone_block(&mut self, block: Block) -> Result<(), AudioError> {
        let (Some(channels), Some(route)) =
            (self.channels.as_mut(), self.routes.microphone.as_ref())
        else {
            return Err(AudioError::Unavailable);
        };
        channels.microphone(&mut self.controller, route, || Ok(block))
    }

    /// Seals and sends one local clipboard payload over the live TLS clipboard route.
    pub fn send_clipboard_copy(
        &mut self,
        payload: DesktopClipboardPayload,
    ) -> Result<(), ClipboardError> {
        let (Some(channels), Some(route)) =
            (self.channels.as_mut(), self.routes.clipboard.as_ref())
        else {
            return Err(ClipboardError::Unavailable);
        };
        let item = self.media_clipboard.prepare_outbound_item(payload)?;
        let format = item.format();
        let revision = self.media_clipboard.bump_revision()?;
        let mut slot = Some(item);
        if route.interleaved() {
            channels.queue_copy(&mut self.controller, route, revision, format, |_, _| {
                slot.take().ok_or(ClipboardError::Unavailable)
            })
        } else {
            channels.copy(&mut self.controller, route, revision, format, |_, _| {
                slot.take().ok_or(ClipboardError::Unavailable)
            })
        }
    }

    /// Dispatches one queued [`InputId`] over the live TLS input route if bound.
    pub fn dispatch_input(&mut self, id: InputId) -> Result<(), InputError> {
        if self.channels.is_none() {
            // When running locally before the host TLS listener is attached, consume
            // via WindowController so held-input tracking stays accurate.
            self.controller
                .dispatch(id)
                .map(|_| ())
                .map_err(|_| InputError::Stale)?;
            return Ok(());
        }
        let (Some(channels), Some(route)) = (self.channels.as_mut(), self.routes.input.as_ref())
        else {
            // Never record phantom local held input while the TLS input route is
            // absent or negotiating; that would block the clean next bind.
            return Err(InputError::Unavailable);
        };
        channels.dispatch(&mut self.controller, route, id)
    }

    /// Handles an SDL keyboard event on a managed Work window. Intercepts
    /// `Ctrl+Alt+Shift+R` (`ReleaseInput`) before any key can reach the host and
    /// immediately triggers full input release, frame clear, and audio/clipboard teardown.
    pub fn handle_sdl_key<S: WorkVideoSink>(
        &mut self,
        scancode: SDL_Scancode,
        modifiers: SDL_Keymod,
        down: bool,
        repeat: bool,
        sink: &mut S,
    ) -> Option<TeardownReport> {
        if self.channels.is_some() && self.routes.input.is_none() {
            if down && !repeat && is_release_input_chord(scancode, modifiers) {
                return Some(self.handle_release_input(sink));
            }
            return None;
        }
        let dispatch = self
            .media_input
            .translate_key_stateful(scancode, modifiers, down, repeat);
        for code in dispatch.modifier_releases {
            if let Ok(id) = self.controller.queue_key(u32::from(code), false) {
                let _ = self.dispatch_input(id);
            }
        }
        for code in dispatch.modifier_presses {
            if let Ok(id) = self.controller.queue_key(u32::from(code), true) {
                let _ = self.dispatch_input(id);
            }
        }
        match dispatch.key {
            TranslatedKey::ReleaseInput => Some(self.handle_release_input(sink)),
            TranslatedKey::HidKey { code, down } => {
                if let Ok(id) = self.controller.queue_key(u32::from(code), down) {
                    let _ = self.dispatch_input(id);
                }
                None
            }
            TranslatedKey::Ignored => None,
        }
    }

    /// Handles a pointer event targeting one managed surface window.
    pub fn handle_sdl_pointer(
        &mut self,
        surface: SurfaceKey,
        x: f32,
        y: f32,
        action: PointerAction,
    ) {
        let released_locally = self.media_input.is_released_locally();
        let down = matches!(action, PointerAction::Down(_));
        if released_locally && !down {
            return;
        }
        let explicit_input_retry = down
            && self.endpoint.role == Role::Control
            && (released_locally
                || self.input_blocked_surface == Some(surface)
                || (self.channels.is_some() && self.routes.input_surface != Some(surface)));
        if explicit_input_retry {
            if released_locally {
                self.media_input.engage();
            }
            if self.soft_suspended {
                self.resume_from_soft_suspend(surface);
            } else if let Some((access, _)) = self.desired.clipboard {
                self.media_clipboard.set_access(access);
            }
            let switched_surface = self
                .routes
                .input_surface
                .is_some_and(|previous| previous != surface);
            if switched_surface {
                self.release_active_pen();
                let _ = self.media_input.release_all_held(&mut self.controller);
                self.media_input.engage();
            }
            let _ = self.windows.focus_surface(&mut self.controller, surface);
            let focused = self.controller.focused().unwrap_or(surface);
            let _ = self.webauthn.set_focused(true);
            self.input_blocked_surface = None;
            if self.endpoint.role == Role::Control {
                self.desired.input = Some(focused);
            }
            self.sync_channels();
            if switched_surface {
                self.routes.input = None;
                self.routes.input_surface = None;
            }
            self.reconcile_channels();
            if self.channels.is_some() {
                // Consume the retry gesture rather than recording a local
                // event that would conflict with or replay into the new route.
                return;
            }
        }
        if self.channels.is_some() && self.routes.input.is_none() {
            return;
        }
        if let Ok(id) = self
            .windows
            .queue_pointer(&mut self.controller, surface, x, y, action)
        {
            let _ = self.dispatch_input(id);
        }
    }

    /// Handles a native mouse wheel event (`SDL_EVENT_MOUSE_WHEEL`) targeting one
    /// managed surface window: verifies confirmed focused surface route (H3), drops
    /// black-bar hits, scales `(dx, dy)` to canonical `i16` wheel ticks, and forwards
    /// over `Channels::send_wheel` (gated by `capabilities.wheel_input`, NEVER retiring
    /// the input channel on `Denied`).
    pub fn handle_sdl_wheel(
        &mut self,
        surface: SurfaceKey,
        mouse_x: f32,
        mouse_y: f32,
        dx: f32,
        dy: f32,
        flipped: bool,
    ) -> usize {
        if self.media_input.is_released_locally() {
            return 0;
        }
        // H3: Require the wheel event's SDL surface to match the confirmed focused route.
        if self.controller.focused() != Some(surface) {
            return 0;
        }
        if self.channels.is_some() && self.routes.input_surface != Some(surface) {
            return 0;
        }
        let Ok(Some(pt)) = self
            .windows
            .map_pointer(&self.controller, surface, mouse_x, mouse_y)
        else {
            return 0;
        };
        let (Ok(px), Ok(py)) = (u32::try_from(pt.physical_x), u32::try_from(pt.physical_y)) else {
            return 0;
        };
        let Some((tick_x, tick_y)) = self.media_input.translate_wheel_ticks(dx, dy, flipped) else {
            return 0;
        };
        if let (Some(channels), Some(route)) = (self.channels.as_mut(), self.routes.input.as_ref())
        {
            match channels.send_wheel(&mut self.controller, route, px, py, tick_x, tick_y) {
                Ok(()) => 1,
                // Gated cleanly by capabilities.wheel_input: never retire input channel on Denied!
                Err(InputError::Denied) => 0,
                Err(_) => 0,
            }
        } else {
            1
        }
    }

    /// Handles a windowless or cross-surface `SDL_EVENT_PEN_PROXIMITY_OUT` (H3),
    /// emitting a terminal zero-pressure lift at the last valid coordinates even
    /// when `windowID == 0` or no Work window currently holds focus.
    pub fn handle_sdl_pen_proximity_out(&mut self, event: &SDL_Event) -> bool {
        if !is_sdl_pen_proximity_out(event) {
            return false;
        }
        if !self.media_input.has_active_pen() {
            return false;
        }
        self.release_active_pen();
        true
    }

    /// Handles an SDL3 pen/stylus event targeting one managed surface window.
    /// Strictly gated by `Role::Control`, `capabilities.pen_input`, `PeripheralClass::Tablet`,
    /// and confirmed focused surface matching (H3). Never retires the input channel on
    /// `Denied` and always emits clean zero-pressure pen-lift on proximity out or release.
    pub fn handle_sdl_pen(&mut self, surface: SurfaceKey, event: &SDL_Event) -> bool {
        if is_sdl_pen_proximity_out(event) {
            return self.handle_sdl_pen_proximity_out(event);
        }
        if self.endpoint.role != Role::Control
            || !self.tablet_granted
            || !self.capabilities.pen_input
        {
            if self.media_input.has_active_pen() {
                self.release_active_pen();
            }
            return false;
        }
        // H3: Require pen target surface to match the confirmed focused route.
        if self.controller.focused() != Some(surface)
            || (self.channels.is_some() && self.routes.input_surface != Some(surface))
        {
            return false;
        }
        let windows = &self.windows;
        let controller = &self.controller;
        let translated = self.media_input.translate_sdl_pen(event, |x, y| {
            let pt = windows.map_pointer(controller, surface, x, y).ok()??;
            Some((
                u32::try_from(pt.physical_x).ok()?,
                u32::try_from(pt.physical_y).ok()?,
            ))
        });
        match translated {
            TranslatedPen::Sample(sample) => {
                if let (Some(channels), Some(route)) =
                    (self.channels.as_mut(), self.routes.input.as_ref())
                {
                    channels
                        .send_pen(&mut self.controller, route, sample)
                        .is_ok()
                } else {
                    true
                }
            }
            TranslatedPen::ProximityOut { .. } => {
                self.release_active_pen();
                true
            }
            TranslatedPen::Ignored => false,
        }
    }

    /// Records a local window move/snap position on `surface`.
    pub fn handle_window_move(&mut self, surface: SurfaceKey, x: i32, y: i32) {
        self.windows.handle_move(surface, x, y);
    }

    /// Marks a minimized surface window as restored.
    pub fn handle_window_restore(&mut self, surface: SurfaceKey) {
        self.windows.handle_restore(surface);
    }

    /// Updates local viewport geometry and letterbox layout for `surface` WITHOUT
    /// sending `QueuedEvent::Action` through `work_input` (which rejects actions, H8).
    pub fn handle_window_resize(&mut self, surface: SurfaceKey, width: u32, height: u32) {
        self.windows.update_local_viewport(surface, width, height);
    }

    /// Updates local minimized state for `surface` WITHOUT sending `QueuedEvent::Action`
    /// through `work_input` (H8).
    pub fn handle_window_minimize(&mut self, surface: SurfaceKey) {
        self.windows.set_local_minimized(surface, true);
    }

    /// Resolves the host-authenticated application ID bound to `surface` (when negotiated
    /// via workspace video) so the caller can issue a real `AppsOperation::CloseWindow`
    /// without sending `QueuedEvent::Action` to `work_input` or guessing synthetic IDs (H8).
    pub fn handle_window_close(&mut self, surface: SurfaceKey) -> Option<u64> {
        self.authenticated_app_for_surface(surface)
    }

    fn mark_all_surfaces_idr_needed(&mut self, extra_surface: Option<SurfaceKey>) {
        if let Some(snapshot) = self.controller.snapshot() {
            for s in &snapshot.surfaces {
                self.media_video.mark_idr_needed(s.key);
            }
        }
        if let Some(surface) = extra_surface {
            self.media_video.mark_idr_needed(surface);
        }
    }

    fn resume_from_soft_suspend(&mut self, focused_surface: SurfaceKey) {
        self.soft_suspended = false;
        if let Some((access, _)) = self.desired.clipboard {
            self.media_clipboard.set_access(access);
        }
        // H2: Demand a fresh keyframe on resume after focus-loss clearing; if incoming video
        // packets/frames were dropped while suspended, schedule video renegotiation so the host
        // encoder emits a clean IDR frame.
        self.mark_all_surfaces_idr_needed(Some(focused_surface));
        if std::mem::take(&mut self.video_keyframe_needed_on_resume)
            && self.has_host_video_tracks
            && self.channels.is_some()
        {
            self.video_request_gen = self.video_request_gen.saturating_add(1).max(1);
            self.video_retry_attempts = 0;
            self.video_terminal_error = None;
            self.pending_video_error_notice = None;
            self.desired.video = true;
        }
    }

    /// Routes native window focus through `MultiWindowManager`, releases held pen on the
    /// previous surface on `A -> B` switches, re-engages local input, updates `desired.input`,
    /// retires the previous surface's input route, and reconciles live TLS channels (H2).
    pub fn handle_window_focus(&mut self, surface: SurfaceKey) {
        self.input_blocked_surface = None;
        let focused = self
            .windows
            .focus_surface(&mut self.controller, surface)
            .ok()
            .and_then(|c| c.current)
            .unwrap_or(surface);
        let switched_surface = self
            .routes
            .input_surface
            .is_some_and(|prev| prev != focused);
        if switched_surface {
            self.release_active_pen();
            let _ = self.media_input.release_all_held(&mut self.controller);
        }
        self.media_input.engage();
        if self.soft_suspended {
            self.resume_from_soft_suspend(focused);
        } else if let Some((access, _)) = self.desired.clipboard {
            self.media_clipboard.set_access(access);
        }
        let _ = self.webauthn.set_focused(true);
        if self.endpoint.role == Role::Control {
            self.desired.input = Some(focused);
        }
        self.sync_channels();
        if switched_surface {
            self.routes.input = None;
            self.routes.input_surface = None;
        }
        self.reconcile_channels();
    }

    /// Immediate safety & privacy teardown on window focus loss: clears frames,
    /// releases all held keys/buttons, and tears down audio & clipboard channels.
    pub fn handle_focus_loss<S: WorkVideoSink>(&mut self, sink: &mut S) -> TeardownReport {
        self.soft_teardown(TeardownReason::FocusLoss, sink)
    }

    /// Immediate safety & privacy teardown on `ReleaseInput` (`Ctrl+Alt+Shift+R`
    /// or toolbar Release Input): releases held keys/buttons, clears frames, and
    /// tears down audio & clipboard channels while keeping the workstation alive.
    pub fn handle_release_input<S: WorkVideoSink>(&mut self, sink: &mut S) -> TeardownReport {
        self.soft_teardown(TeardownReason::ReleaseInput, sink)
    }

    /// Clean user disconnect (leaves the workstation running on the PC): tears down
    /// frames, held inputs, audio, clipboard, TLS channels, and auxiliary windows.
    pub fn handle_disconnect<S: WorkVideoSink>(&mut self, sink: &mut S) -> TeardownReport {
        self.release_active_pen();
        self.abort_webauthn_before_teardown(WebAuthnCancelReason::Disconnected);
        let release = self.media_input.release_all_held(&mut self.controller);
        let _ = self.controller.disconnect();
        self.hard_teardown(TeardownReason::Disconnect, release, sink)
    }

    /// Handoff teardown (releases control so another granted device can take it):
    /// tears down frames, held inputs, audio, clipboard, TLS channels, and windows.
    pub fn handle_handoff<S: WorkVideoSink>(&mut self, sink: &mut S) -> TeardownReport {
        self.release_active_pen();
        self.abort_webauthn_before_teardown(WebAuthnCancelReason::Disconnected);
        let release = self.media_input.release_all_held(&mut self.controller);
        let _ = self
            .controller
            .handoff(self.stamp.generation, self.stamp.selection_revision);
        self.hard_teardown(TeardownReason::Handoff, release, sink)
    }

    /// Immediate teardown on host revocation, isolation loss, or identity change.
    pub fn handle_revocation<S: WorkVideoSink>(
        &mut self,
        reason: LossReason,
        sink: &mut S,
    ) -> TeardownReport {
        self.release_active_pen();
        let wa_reason = if reason == LossReason::IsolationLost {
            WebAuthnCancelReason::IsolationLost
        } else {
            WebAuthnCancelReason::GrantRevoked
        };
        self.abort_webauthn_before_teardown(wa_reason);
        let release = self.media_input.release_all_held(&mut self.controller);
        let _ = self.controller.lose(reason);
        self.hard_teardown(TeardownReason::Revoked(reason), release, sink)
    }

    /// Immediate teardown on unexpected TLS/network connection loss, invoking `before_destroy`
    /// STRICTLY BEFORE any managed window or SDL renderer is destroyed (H1).
    pub fn handle_connection_lost_with_hook<S: WorkVideoSink>(
        &mut self,
        sink: &mut S,
        before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> TeardownReport {
        self.media_input.clear_pen();
        self.abort_webauthn_before_teardown(WebAuthnCancelReason::Disconnected);
        let release = self.media_input.release_all_held(&mut self.controller);
        let _ = self.controller.connection_lost();
        self.hard_teardown_with_hook(
            TeardownReason::ConnectionLost,
            release,
            sink,
            before_destroy,
        )
    }

    /// Immediate teardown when the host reports the workstation ended/signed out.
    pub fn handle_host_ended<S: WorkVideoSink>(&mut self, sink: &mut S) -> TeardownReport {
        self.release_active_pen();
        self.abort_webauthn_before_teardown(WebAuthnCancelReason::Disconnected);
        let release = self.media_input.release_all_held(&mut self.controller);
        let _ = self.controller.host_ended();
        self.hard_teardown(TeardownReason::HostEnded, release, sink)
    }

    fn abort_webauthn_before_teardown(&mut self, reason: WebAuthnCancelReason) {
        if let Some(out) = self.webauthn.abort_with_reason(reason) {
            self.send_webauthn_outbound(out);
        }
    }

    fn soft_teardown<S: WorkVideoSink>(
        &mut self,
        reason: TeardownReason,
        sink: &mut S,
    ) -> TeardownReport {
        self.release_active_pen();
        let release = self.media_input.release_all_held(&mut self.controller);
        self.pending_decode_pictures.clear();
        self.media_video.clear_all(sink);
        self.windows.clear_all_frames();
        self.mark_all_surfaces_idr_needed(None);
        if self.has_host_video_tracks {
            // H2: Clearing live video decoders discards reference state even when zero
            // intervening packets arrive before refocus, so always schedule a fresh IDR
            // renegotiation on resume!
            self.video_keyframe_needed_on_resume = true;
        }
        self.media_audio.teardown();
        self.media_clipboard.teardown();
        let webauthn_cancel = match reason {
            TeardownReason::FocusLoss => self.webauthn.on_focus_lost(),
            _ => self.webauthn.cancel(None),
        };
        if let Some(out) = webauthn_cancel {
            self.send_webauthn_outbound(out);
        }
        self.controller
            .stop_audio(nightjar_policy::workstation::AudioDirection::Playback);
        self.controller
            .stop_audio(nightjar_policy::workstation::AudioDirection::Microphone);
        self.controller.stop_clipboard();
        // H2: Suspend channel reconciliation until explicit refocus AND clear ALL routes
        // retired above (`playback`, `microphone`, `clipboard`, and `input` retired by
        // `release_all_held`) so subsequent `poll()` ticks CANNOT reopen playback, microphone,
        // clipboard, or input before refocus! Keep an already-bound `routes.webauthn` handle
        // intact because `self.controller` keeps `Service::WebAuthn` alive across focus loss
        // (only aborting any in-flight ceremony above via `on_focus_lost`).
        self.soft_suspended = true;
        self.routes.playback = None;
        self.routes.microphone = None;
        self.routes.clipboard = None;
        self.routes.input = None;
        self.routes.input_surface = None;
        self.confirmed_clipboard_access = None;
        self.pending_clipboard_bind = None;
        self.desired.input = None;
        self.input_blocked_surface = None;
        self.sync_channels();
        TeardownReport {
            reason,
            release,
            frames_cleared: true,
            audio_torn_down: true,
            clipboard_torn_down: true,
            windows_destroyed: false,
        }
    }

    fn hard_teardown<S: WorkVideoSink>(
        &mut self,
        reason: TeardownReason,
        release: ReleaseReport,
        sink: &mut S,
    ) -> TeardownReport {
        self.hard_teardown_with_hook(reason, release, sink, |_| {})
    }

    fn hard_teardown_with_hook<S: WorkVideoSink>(
        &mut self,
        reason: TeardownReason,
        release: ReleaseReport,
        sink: &mut S,
        before_destroy: impl FnMut(&[NativeWindowId]),
    ) -> TeardownReport {
        self.release_active_pen();
        self.active = false;
        self.soft_suspended = false;
        self.video_keyframe_needed_on_resume = false;
        self.has_presented_frame = false;
        self.media_video.clear_all(sink);
        self.media_audio.teardown();
        self.media_clipboard.teardown();
        let webauthn_reason = match reason {
            TeardownReason::Revoked(LossReason::IsolationLost) => {
                WebAuthnCancelReason::IsolationLost
            }
            TeardownReason::Revoked(_) => WebAuthnCancelReason::GrantRevoked,
            _ => WebAuthnCancelReason::Disconnected,
        };
        if let Some(out) = self.webauthn.abort_with_reason(webauthn_reason) {
            self.send_webauthn_outbound(out);
        }
        self.controller
            .stop_audio(nightjar_policy::workstation::AudioDirection::Playback);
        self.controller
            .stop_audio(nightjar_policy::workstation::AudioDirection::Microphone);
        self.controller.stop_clipboard();
        self.controller.stop_webauthn();
        let preserve_resumable = matches!(
            reason,
            TeardownReason::Disconnect | TeardownReason::ConnectionLost
        ) && self.endpoint.role == Role::Control;
        self.abort_pending_file(en("Connection lost; confirm resume after reattaching."));
        self.pending_video = None;
        self.pending_service_bind = None;
        self.pending_clipboard_bind = None;
        self.local_outbound_sync_pending = false;
        self.active_transfer_id = None;
        self.needs_transport_reset = false;
        self.desired = DesiredChannels::default();
        self.clipboard_grants = None;
        self.confirmed_clipboard_access = None;
        self.video_retry_attempts = 0;
        self.video_terminal_error = None;
        self.pending_video_error_notice = None;
        // M3: Truncate & unlink open verified staging handles BEFORE releasing reservations.
        for job in self.pending_download_publishes.drain(..) {
            cleanup_verified_staging_handle(Some(job.handle), Some(&job.staging_path));
            drop(job.staging_reservation);
        }
        if preserve_resumable {
            // Preserve paused FileBindings & staging handles so a subsequent reconnect on
            // the same WindowController can resume over RWBN kind 8 with fresh consent.
            for transfer in self.file_transfers.values_mut() {
                transfer.mark_disconnected_resumable();
            }
        } else {
            self.pending_file_cancels.clear();
            self.pending_file_cancels_overflowed = false;
            self.controller.stop_files();
            self.transfers.clear();
            self.file_transfers.clear();
        }
        self.video = None;
        self.pending_decode_pictures.clear();
        self.has_host_video_tracks = false;
        self.authenticated_window_apps.clear();
        self.authenticated_apps_video_revision = None;
        self.authenticated_apps_track_count = 0;
        if let Some(mut channels) = self.channels.take() {
            channels.close(&mut self.controller);
            if preserve_resumable {
                for stream in channels.into_unconfirmed_file_cancels() {
                    self.queue_pending_file_cancel(stream);
                }
            }
        }
        self.routes.clear();
        self.pending_input_surface = None;
        self.input_blocked_surface = None;
        #[cfg(test)]
        if let Some(trace) = self.drop_trace.as_ref()
            && let Ok(mut guard) = trace.lock()
        {
            guard.push("runtime_destroy_windows");
        }
        self.windows.destroy_all_with_hook(before_destroy);
        TeardownReport {
            reason,
            release,
            frames_cleared: true,
            audio_torn_down: true,
            clipboard_torn_down: true,
            windows_destroyed: true,
        }
    }

    fn sync_channels(&mut self) {
        if let Some(channels) = self.channels.as_mut()
            && channels.sync(&mut self.controller).is_err()
        {
            // H2: Escalate fatal transport sync failure into full connection-loss teardown.
            channels.close(&mut self.controller);
            if let Some(closed) = self.channels.take() {
                for stream in closed.into_unconfirmed_file_cancels() {
                    self.queue_pending_file_cancel(stream);
                }
            }
            self.routes.clear();
            self.confirmed_clipboard_access = None;
            self.pending_clipboard_bind = None;
            self.pending_service_bind = None;
            self.pending_input_surface = None;
            self.pending_video = None;
            self.abort_pending_file(en("Connection lost; confirm resume after reattaching."));
            self.transport_failed = true;
        }
    }

    /// Clean teardown using the caller's live [`WorkVideoSink`] (for coordinator shutdown).
    pub fn shutdown_with_sink<S: WorkVideoSink>(&mut self, sink: &mut S) {
        let _ = self.handle_disconnect(sink);
    }

    /// Fallback teardown using a [`NoopVideoSink`] (for last-resort `Drop`).
    pub fn shutdown_now(&mut self) {
        let mut sink = NoopVideoSink::default();
        let _ = self.handle_disconnect(&mut sink);
    }
}

impl<B: NativeWindowBackend> Drop for WorkSessionRuntime<B> {
    fn drop(&mut self) {
        if self.active || self.windows.surface_count() > 0 || self.channels.is_some() {
            self.shutdown_now();
        }
    }
}

fn parse_presentation_id(scope: &str) -> u64 {
    if let Ok(parsed) = scope.trim().parse::<u64>()
        && parsed != 0
    {
        return parsed;
    }
    // Deterministic nonzero fallback when the host supplies an opaque non-numeric scope token.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in scope.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash.max(1)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod modal_focus_tests {
    use super::*;
    use crate::workstation::windows::test_backend::FakeWindowBackend;
    use nightjar_policy::workstation::windows::{Rect, Surface, SurfaceKind};

    #[test]
    fn handle_window_focus_redirects_desired_input_and_switch_to_modal_child() {
        let id = ClientIdentity::generate().unwrap();
        let record = HostRecord {
            unique_id: "pc-modal-focus".into(),
            name: "WorkstationPC".into(),
            address: "127.0.0.1".into(),
            http_port: 47989,
            https_port: 47984,
            server_certificate: Some(id.certificate_pem().to_owned()),
            ..Default::default()
        };
        let ticket = AttachmentTicket {
            resume_binding: Some("fee1471200c4413891d90e8c64980b17".into()),
            attachment_token: "work_tok_modal".into(),
            generation: 11,
            role: WireRole::Control,
            scope: "7".into(),
            work_alpn: WORK_ALPN.into(),
            work_port: 47991,
        };
        let mut rt = WorkSessionRuntime::open_from_ticket(
            1,
            ticket,
            &record,
            &id,
            FakeWindowBackend::default(),
        )
        .unwrap();
        let mut sink = NoopVideoSink::default();

        let parent = Surface {
            key: SurfaceKey::new(WindowId::new(10), Incarnation::new(1)),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            scale_pct: 100,
        };
        let dialog = Surface {
            key: SurfaceKey::new(WindowId::new(11), Incarnation::new(1)),
            kind: SurfaceKind::Dialog,
            parent: Some(parent.key),
            modal: true,
            bounds: Rect {
                x: 100,
                y: 100,
                width: 400,
                height: 300,
            },
            scale_pct: 100,
        };
        rt.switch_presentation(PresentationMode::AppWindows);
        rt.reconcile_snapshot(
            SurfaceSnapshot {
                stamp: rt.stamp(),
                revision: 1,
                surfaces: vec![parent, dialog],
                focused: Some(dialog.key),
            },
            &mut sink,
        )
        .unwrap();

        // Simulate an existing input route bound to the parent surface with a held remote key;
        // switching surfaces must release all held inputs before retiring the old route while
        // keeping `media_input` engaged for the newly focused surface.
        rt.routes.input_surface = Some(parent.key);
        let _ = rt.media_input.translate_key_stateful(
            sdl3_sys::everything::SDL_SCANCODE_A,
            sdl3_sys::everything::SDL_KMOD_NONE,
            true,
            false,
        );
        assert!(rt.media_input.held_remote_keys().contains(&0x04));
        rt.handle_window_focus(parent.key);
        assert_eq!(rt.desired.input, Some(dialog.key));
        assert!(
            rt.media_input.held_remote_keys().is_empty(),
            "switching surfaces must release held remote keys before retiring the old input route"
        );
        assert!(
            !rt.media_input.is_released_locally(),
            "focusing the new surface must keep media_input engaged"
        );
        assert!(
            rt.routes.input_surface.is_none(),
            "old parent route must be retired when modal redirection selects the dialog child"
        );
    }

    #[test]
    fn handle_sdl_key_uses_stateful_translation_for_smart_chords_and_modifier_releases() {
        use nightjar_desktop_media::workstation::input::WorkShortcutMode;
        use sdl3_sys::everything::*;

        let id = ClientIdentity::generate().unwrap();
        let record = HostRecord {
            unique_id: "pc-key-routing".into(),
            name: "WorkstationPC".into(),
            address: "127.0.0.1".into(),
            http_port: 47989,
            https_port: 47984,
            server_certificate: Some(id.certificate_pem().to_owned()),
            ..Default::default()
        };
        let ticket = AttachmentTicket {
            resume_binding: Some("fee1471200c4413891d90e8c64980b18".into()),
            attachment_token: "tok-keys".to_owned(),
            generation: 2,
            role: WireRole::Control,
            scope: "desktop".to_owned(),
            work_alpn: WORK_ALPN.to_owned(),
            work_port: 47991,
        };
        let mut rt = WorkSessionRuntime::open_from_ticket(
            1,
            ticket,
            &record,
            &id,
            FakeWindowBackend::default(),
        )
        .expect("attach");
        let mut sink = NoopVideoSink::default();
        let display = Surface {
            key: SurfaceKey::new(WindowId::new(1), Incarnation::new(1)),
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            scale_pct: 100,
        };
        rt.reconcile_snapshot(
            SurfaceSnapshot {
                stamp: rt.stamp(),
                revision: 1,
                surfaces: vec![display],
                focused: Some(display.key),
            },
            &mut sink,
        )
        .unwrap();
        rt.controller
            .accept_surface_frame(SurfaceFrame {
                stamp: rt.stamp(),
                snapshot_revision: 1,
                surface: display.key,
                revision: 1,
            })
            .unwrap();

        rt.media_input_mut()
            .shortcut_policy_mut()
            .set_mode(WorkShortcutMode::Smart);

        // 1. Alt down followed by Alt+Tab local intercept must release held Alt on controller.
        assert!(
            rt.handle_sdl_key(SDL_SCANCODE_LALT, SDL_KMOD_NONE, true, false, &mut sink)
                .is_none()
        );
        assert_eq!(rt.controller.held_inputs().len(), 1);
        assert!(
            rt.handle_sdl_key(SDL_SCANCODE_TAB, SDL_KMOD_LALT, true, false, &mut sink)
                .is_none()
        );
        assert!(
            rt.controller.held_inputs().is_empty(),
            "local Alt+Tab intercept must dispatch held LAlt release to controller"
        );

        // 2. Smart Win+E defers LGUI down, then dispatches LGUI down + E down (both held),
        //    and releases both cleanly on key-up.
        assert!(
            rt.handle_sdl_key(SDL_SCANCODE_LGUI, SDL_KMOD_NONE, true, false, &mut sink)
                .is_none()
        );
        assert!(rt.controller.held_inputs().is_empty());
        assert!(
            rt.handle_sdl_key(SDL_SCANCODE_E, SDL_KMOD_LGUI, true, false, &mut sink)
                .is_none()
        );
        assert_eq!(rt.controller.held_inputs().len(), 2);
        assert!(
            rt.handle_sdl_key(SDL_SCANCODE_E, SDL_KMOD_LGUI, false, false, &mut sink)
                .is_none()
        );
        assert_eq!(rt.controller.held_inputs().len(), 1);
        assert!(
            rt.handle_sdl_key(SDL_SCANCODE_LGUI, SDL_KMOD_NONE, false, false, &mut sink)
                .is_none()
        );
        assert!(rt.controller.held_inputs().is_empty());
    }
}
