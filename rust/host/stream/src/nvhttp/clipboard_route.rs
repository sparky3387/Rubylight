//! `/actions/clipboard`: reading and writing the PC's clipboard, text and images, within their limits.

use super::*;

/// What `/actions/clipboard` carries: `type=text`, or `type=png` while the
/// host's `clipboard_image` setting is on (`docs/native-api.md`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClipboardType {
    Text,
    Png,
}
fn clipboard_type(args: &Args) -> Option<ClipboardType> {
    match args.get("type").map(String::as_str) {
        Some("text") => Some(ClipboardType::Text),
        Some("png") => Some(ClipboardType::Png),
        _ => None,
    }
}
/// The longest body a device may send for `kind`: the 1 MiB of the other
/// routes for text, `clipboard_image_max_mb` for an image.
fn clipboard_limit(h: &Shared, kind: Option<ClipboardType>) -> usize {
    match kind {
        Some(ClipboardType::Png) => {
            let max = h.config.read().unwrap().clipboard_image_max_bytes();
            usize::try_from(max).unwrap_or(usize::MAX)
        }
        _ => 1024 * 1024,
    }
}
/// What a refused body of `kind` is called in the log.
fn clipboard_what(kind: Option<ClipboardType>) -> &'static str {
    match kind {
        Some(ClipboardType::Png) => "an image",
        _ => "a copy",
    }
}
/// How often a device that isn't paired gets a refusal logged.
pub const UNPAIRED_REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(60);
/// How many addresses get a refusal logged in one interval.
pub const UNPAIRED_REFUSAL_LOG_PEERS: usize = 64;
/// Size refusals of devices that aren't paired, refused before they are
/// authenticated: logged once per address in [`UNPAIRED_REFUSAL_LOG_INTERVAL`]
/// (IPv6 per /64, as a device's privacy addresses rotate within it), for at
/// most [`UNPAIRED_REFUSAL_LOG_PEERS`] addresses, so one on the network can't
/// fill the log.
pub struct RefusalLog(pub Mutex<BTreeMap<std::net::IpAddr, (Instant, u32)>>);
static UNPAIRED_REFUSALS: RefusalLog = RefusalLog::new();
impl Default for RefusalLog {
    fn default() -> Self {
        Self::new()
    }
}
impl RefusalLog {
    pub const fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }
    /// Whether `peer`'s refusal at `now` is logged: with the count left
    /// unlogged since its last line, or `None` while it is suppressed too.
    pub fn admit(&self, peer: std::net::IpAddr, now: Instant) -> Option<u32> {
        let peer = match peer.to_canonical() {
            std::net::IpAddr::V6(v6) => {
                std::net::IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into())
            }
            v4 => v4,
        };
        let mut logged = self.0.lock().unwrap();
        if let Some((at, suppressed)) = logged.get_mut(&peer)
            && now.saturating_duration_since(*at) < UNPAIRED_REFUSAL_LOG_INTERVAL
        {
            *suppressed = suppressed.saturating_add(1);
            return None;
        }
        let suppressed = logged.remove(&peer).map_or(0, |(_, suppressed)| suppressed);
        // Only addresses refused within the interval are held.
        logged.retain(|_, (at, _)| {
            now.saturating_duration_since(*at) < UNPAIRED_REFUSAL_LOG_INTERVAL
        });
        if logged.len() >= UNPAIRED_REFUSAL_LOG_PEERS {
            return None;
        }
        logged.insert(peer, (now, 0));
        Some(suppressed)
    }
}
/// Whether `c` comes from a paired, enabled device, as [`authenticated`]
/// finds it, without noting a request.
fn paired_connection(h: &Shared, c: &Connection) -> bool {
    c.tls
        && c.certificate.as_deref().is_some_and(|der| {
            h.paired
                .read()
                .unwrap()
                .client_by_certificate(der)
                .is_some()
        })
}
/// Image clipboard requests take turns: each holds up to the image limit as
/// its body or copy, and far more while it converts, so they would add up.
/// A device asking again before its last image request has ended is
/// refused, so one device can't queue ahead of the others.
pub struct ImageTurns {
    pub devices: Mutex<BTreeSet<String>>,
    turn: tokio::sync::Semaphore,
}
pub static IMAGE_TURNS: ImageTurns = ImageTurns::new();
/// A device's image request, holding the turn until it is dropped.
pub struct ImageTurn<'a> {
    _turn: tokio::sync::SemaphorePermit<'a>,
    _device: ImageDevice<'a>,
}
pub struct ImageDevice<'a>(&'a ImageTurns, String);
impl Drop for ImageDevice<'_> {
    fn drop(&mut self) {
        self.0.devices.lock().unwrap().remove(&self.1);
    }
}
impl Default for ImageTurns {
    fn default() -> Self {
        Self::new()
    }
}
impl ImageTurns {
    pub const fn new() -> Self {
        Self {
            devices: Mutex::new(BTreeSet::new()),
            turn: tokio::sync::Semaphore::const_new(1),
        }
    }
    /// Claims `device`'s per-device slot before any slow upload starts.
    pub fn reserve(&self, device: &str) -> Option<ImageDevice<'_>> {
        self.devices
            .lock()
            .unwrap()
            .insert(device.to_owned())
            .then(|| ImageDevice(self, device.to_owned()))
    }
    /// Acquires the global conversion turn once upload bytes are ready.
    pub async fn convert<'a>(&'a self, device: ImageDevice<'a>) -> ImageTurn<'a> {
        let turn = self
            .turn
            .acquire()
            .await
            .expect("the image turn is never closed");
        ImageTurn {
            _turn: turn,
            _device: device,
        }
    }
    /// The turn of `device`, after any other image request has ended, or
    /// `None` while one of its own is waiting or running.
    pub async fn take(&self, device: &str) -> Option<ImageTurn<'_>> {
        let device = self.reserve(device)?;
        Some(self.convert(device).await)
    }
}
pub fn clipboard_client(
    h: &Shared,
    c: &Connection,
    permission: u32,
    args: &Args,
) -> Result<(ClipboardType, String)> {
    let client = authenticated(h, c, permission)?;
    if client.perm & ((1 << 25) | (1 << 26)) == 0 {
        bail!("view permission required");
    }
    let kind = match clipboard_type(args) {
        Some(ClipboardType::Png) if !h.config.read().unwrap().clipboard_image() => {
            bail!("the image clipboard is off on this host")
        }
        Some(kind) => kind,
        None => bail!("only text and PNG clipboard data are supported"),
    };
    let sessions: Vec<_> = h
        .sessions
        .lock()
        .unwrap()
        .active
        .values()
        .filter(|s| s.launch.client.uuid == client.uuid && !s.stopping())
        .cloned()
        .collect();
    if sessions.is_empty() {
        bail!("clipboard access requires an active session");
    }
    // The clipboard belongs to the person using the PC, not to a device
    // playing in the background.
    if sessions.iter().any(|s| {
        crate::stream::effective_config(h, &s.launch).map_or(true, |config| {
            butterpollo_session::background::enabled(&config) || crate::nucleus::player(&config)
        })
    }) {
        bail!("clipboard access is off for background streams");
    }
    if !sessions.iter().any(|s| h.device_guests.full_access(s)) {
        bail!("clipboard access requires keyboard and mouse permission");
    }
    Ok((kind, client.uuid))
}
pub(super) async fn clipboard_read(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    Query(args): Query<Args>,
) -> Response {
    let Ok((kind, device)) = clipboard_client(&h, &c, 1 << 17, &args) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if kind == ClipboardType::Png {
        let Some(turn) = IMAGE_TURNS.take(&device).await else {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        };
        let max = clipboard_limit(&h, Some(kind));
        // The turn goes with the copy, which outlives a dropped request.
        let read = move || {
            let _turn = turn;
            clipboard::read_png(max)
        };
        return match tokio::task::spawn_blocking(read).await {
            Ok(Ok(Some(png))) => ([(header::CONTENT_TYPE, "image/png")], png).into_response(),
            Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
            // The device did nothing wrong: an image this host can't
            // convert is 415 whatever is wrong with it.
            Ok(Err(error)) => {
                clipboard_image_failure("reading", &error, StatusCode::UNSUPPORTED_MEDIA_TYPE)
            }
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    match tokio::task::spawn_blocking(clipboard::read).await {
        Ok(Ok(text)) => {
            ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response()
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
/// The body takes no more memory than the type's limit: a longer one is 413
/// before it is read, if it says so, and once it passes the limit if not.
/// An image's dimensions are then checked before its pixels are decoded
/// (`butterpollo_session::clipboard_image`).
pub async fn clipboard_write(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    Query(args): Query<Args>,
    request: axum::extract::Request,
) -> Response {
    // Refused before anything else, as the 1 MiB request limit was.
    let limit = clipboard_limit(&h, clipboard_type(&args));
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.trim().parse::<u64>().ok());
    if let Some(length) = declared.filter(|length| *length > limit as u64) {
        let what = clipboard_what(clipboard_type(&args));
        if paired_connection(&h, &c) {
            tracing::warn!(
                "Clipboard: refused {what} of {length} bytes by its Content-Length, over the limit of {limit} bytes"
            );
        } else if let Some(suppressed) = UNPAIRED_REFUSALS.admit(c.peer.ip(), Instant::now()) {
            tracing::warn!(
                "Clipboard: refused {what} of {length} bytes by its Content-Length from unpaired {}, over the limit of {limit} bytes ({suppressed} more from it unlogged)",
                c.peer.ip().to_canonical()
            );
        }
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok((kind, device)) = clipboard_client(&h, &c, 1 << 16, &args) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if kind == ClipboardType::Png && !is_png_content_type(request.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    // Claim the device's slot before reading the upload body so one client
    // cannot queue parallel image uploads; hold the global conversion turn only
    // once the upload finishes so slow clients never stall other devices.
    let device_slot = if kind == ClipboardType::Png {
        match IMAGE_TURNS.reserve(&device) {
            Some(slot) => Some(slot),
            None => return StatusCode::TOO_MANY_REQUESTS.into_response(),
        }
    } else {
        None
    };
    let body = match body_within(request.into_body(), limit).await {
        Ok(body) => body,
        Err(status) => {
            if status == StatusCode::PAYLOAD_TOO_LARGE {
                tracing::warn!(
                    "Clipboard: refused {} whose body passed the limit of {limit} bytes",
                    clipboard_what(Some(kind))
                );
            }
            return status.into_response();
        }
    };
    let turn = match device_slot {
        Some(slot) => Some(IMAGE_TURNS.convert(slot).await),
        None => None,
    };
    if kind == ClipboardType::Png {
        let write = move || {
            let _turn = turn;
            clipboard::write_png(&body)
        };
        return match tokio::task::spawn_blocking(write).await {
            Ok(Ok(())) => StatusCode::OK.into_response(),
            Ok(Err(error)) => clipboard_image_failure("writing", &error, StatusCode::BAD_REQUEST),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    let Ok(text) = String::from_utf8(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match tokio::task::spawn_blocking(move || clipboard::write(&text)).await {
        Ok(Ok(())) => StatusCode::OK.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
fn is_png_content_type(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("image/png"))
}
/// A request body of at most `limit` bytes: 413 once it passes that, 400
/// when it can't be read.
async fn body_within(mut body: axum::body::Body, limit: usize) -> Result<Vec<u8>, StatusCode> {
    use axum::body::HttpBody;
    let mut bytes = Vec::new();
    while let Some(frame) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await
    {
        let Ok(data) = frame.map_err(|_| StatusCode::BAD_REQUEST)?.into_data() else {
            continue;
        };
        if bytes.len() + data.len() > limit {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&data);
    }
    Ok(bytes)
}
/// 413 for an image over the limit, `malformed` for one that can't be
/// converted, 500 when the clipboard itself failed. Each is logged.
fn clipboard_image_failure(doing: &str, error: &anyhow::Error, malformed: StatusCode) -> Response {
    use butterpollo_session::clipboard_image::ImageError;
    let status = match error.downcast_ref::<ImageError>() {
        Some(ImageError::TooLarge | ImageError::TooManyBytes { .. }) => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        Some(ImageError::Unsupported(_)) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        Some(ImageError::NotPng | ImageError::Malformed(_)) => malformed,
        None => StatusCode::INTERNAL_SERVER_ERROR,
    };
    tracing::warn!("Clipboard: {doing} an image failed ({status}): {error:#}");
    status.into_response()
}

/// Checks paired TLS session + clipboard & optional file-transfer permissions for
/// `/api/v1/clipboard/blob` and `/api/v1/file-transfer/*`.
fn active_clipboard_device(
    h: &Shared,
    c: &Connection,
    permission: u32,
    require_file_transfer: bool,
) -> Result<String> {
    let client = authenticated(h, c, permission)?;
    if client.perm & ((1 << 25) | (1 << 26)) == 0 {
        bail!("view permission required");
    }
    if require_file_transfer && !h.config.read().unwrap().file_transfer() {
        bail!("file transfer is off on this host");
    }
    let sessions: Vec<_> = h
        .sessions
        .lock()
        .unwrap()
        .active
        .values()
        .filter(|s| s.launch.client.uuid == client.uuid && !s.stopping())
        .cloned()
        .collect();
    if sessions.is_empty() {
        bail!("clipboard access requires an active session");
    }
    if sessions.iter().any(|s| {
        crate::stream::effective_config(h, &s.launch).map_or(true, |config| {
            butterpollo_session::background::enabled(&config) || crate::nucleus::player(&config)
        })
    }) {
        bail!("clipboard access is off for background streams");
    }
    if !sessions.iter().any(|s| h.device_guests.full_access(s)) {
        bail!("clipboard access requires keyboard and mouse permission");
    }
    Ok(client.uuid)
}

/// `POST /api/v1/clipboard/blob`: uploads an out-of-band PNG or large file-offer JSON
/// for `KIND_REF = 3` clipboard sync frames.
pub(super) async fn clipboard_blob_upload(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: axum::extract::Request,
) -> Response {
    use rubylight_protocol::clipboard_sync::{MAX_BLOB_BYTES, MIME_FILE_OFFER, MIME_PNG};
    let mime = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::trim)
        .unwrap_or(MIME_PNG)
        .to_ascii_lowercase();
    let is_offer = mime == MIME_FILE_OFFER;
    if !is_offer && mime != MIME_PNG {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let perm = if is_offer {
        (1 << 16) | butterpollo_session::native::FILE_UPLOAD
    } else {
        1 << 16
    };
    let Ok(device) = active_clipboard_device(&h, &c, perm, is_offer) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let limit = if is_offer {
        1024 * 1024
    } else {
        let cfg = h.config.read().unwrap();
        if !cfg.clipboard_image() {
            return StatusCode::FORBIDDEN.into_response();
        }
        usize::try_from(cfg.clipboard_image_max_bytes())
            .unwrap_or(MAX_BLOB_BYTES)
            .min(MAX_BLOB_BYTES)
    };
    let body = match body_within(request.into_body(), limit).await {
        Ok(b) => b,
        Err(status) => return status.into_response(),
    };
    let Ok(blob_ref) =
        crate::stream::clipboard_blobs::CLIPBOARD_BLOBS.insert_blob(&device, &mime, body, limit)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(json) = blob_ref.encode_json() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    ([(header::CONTENT_TYPE, "application/json")], json).into_response()
}

/// `GET /api/v1/clipboard/blob/{id}`: downloads a host-stored out-of-band clipboard blob.
pub(super) async fn clipboard_blob_download(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let Ok(device) = active_clipboard_device(&h, &c, 1 << 17, false) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some((mime, data)) = crate::stream::clipboard_blobs::CLIPBOARD_BLOBS.get_blob(&device, &id)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ct = axum::http::HeaderValue::from_str(&mime)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("application/octet-stream"));
    ([(header::CONTENT_TYPE, ct)], data).into_response()
}

/// Bounds concurrent `GET /api/v1/file-transfer/{id}/{index}` reads (up to 64 MiB each)
/// so parallel requests cannot exhaust host memory or saturate Tokio's blocking pool.
static FILE_TRANSFER_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// `GET /api/v1/file-transfer/{id}/{index}`: downloads one file from a host clipboard file
/// offer (supports `Range: bytes=N-` / `Range: bytes=N-M`).
pub(super) async fn file_transfer_download(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    axum::extract::Path((id, index)): axum::extract::Path<(String, usize)>,
    headers: axum::http::HeaderMap,
) -> Response {
    use std::io::{Read, Seek, SeekFrom};
    let perm = (1 << 17) | butterpollo_session::native::FILE_DOWNLOAD;
    let Ok(device) = active_clipboard_device(&h, &c, perm, true) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some((path, expected_size)) =
        crate::stream::clipboard_blobs::CLIPBOARD_BLOBS.host_offer_file(&device, &id, index)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(read_permit) = FILE_TRANSFER_READS.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let read_res = tokio::task::spawn_blocking(
        move || -> std::result::Result<(StatusCode, Vec<u8>, Option<String>), StatusCode> {
            // Keep the semaphore permit alive for the full duration of the blocking read so
            // disconnecting HTTP clients cannot cancel the request future and release the slot
            // while a 64 MiB read is still running on Tokio's blocking pool.
            let _read_permit = read_permit;
            // Open under signed-in user impersonation with FILE_FLAG_OPEN_REPARSE_POINT and
            // handle verification to prevent SYSTEM privilege disclosure and symlink TOCTOU.
            let mut file = crate::stream::clipboard_blobs::open_host_offer_file(&path).map_err(
                |err| match err {
                    crate::stream::clipboard_blobs::HostFileOpenError::NotFound => {
                        StatusCode::NOT_FOUND
                    }
                    crate::stream::clipboard_blobs::HostFileOpenError::Forbidden => {
                        StatusCode::FORBIDDEN
                    }
                },
            )?;
            let actual_len = file
                .metadata()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .len()
                .min(expected_size);
            let (start, end, partial) =
                if let Some(spec) = range_hdr.as_deref().and_then(|s| s.strip_prefix("bytes=")) {
                    let mut parts = spec.splitn(2, '-');
                    let s = parts
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                        .ok_or(StatusCode::RANGE_NOT_SATISFIABLE)?;
                    let e = match parts.next() {
                        Some("") | None => actual_len.saturating_sub(1),
                        Some(v) => v
                            .parse::<u64>()
                            .ok()
                            .ok_or(StatusCode::RANGE_NOT_SATISFIABLE)?
                            .min(actual_len.saturating_sub(1)),
                    };
                    if s > e || (actual_len > 0 && s >= actual_len) {
                        return Err(StatusCode::RANGE_NOT_SATISFIABLE);
                    }
                    (s, e, true)
                } else {
                    (0, actual_len.saturating_sub(1), false)
                };
            if actual_len == 0 {
                if partial {
                    return Err(StatusCode::RANGE_NOT_SATISFIABLE);
                }
                return Ok((StatusCode::OK, Vec::new(), None));
            }
            let to_read = (end - start + 1) as usize;
            if to_read > 64 * 1024 * 1024 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            file.seek(SeekFrom::Start(start))
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let mut buf = vec![0u8; to_read];
            file.read_exact(&mut buf)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let cr = partial.then(|| format!("bytes {start}-{end}/{actual_len}"));
            Ok((
                if partial {
                    StatusCode::PARTIAL_CONTENT
                } else {
                    StatusCode::OK
                },
                buf,
                cr,
            ))
        },
    )
    .await;
    match read_res {
        Ok(Ok((status, data, Some(cr)))) => (
            status,
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CONTENT_RANGE, cr),
            ],
            data,
        )
            .into_response(),
        Ok(Ok((status, data, None))) => (
            status,
            [(header::CONTENT_TYPE, "application/octet-stream")],
            data,
        )
            .into_response(),
        Ok(Err(status)) => status.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `POST /api/v1/file-transfer/chunk/{ticket}`: client delivers one requested chunk for an
/// inbound client-to-host clipboard file offer.
pub(super) async fn file_transfer_chunk_upload(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    axum::extract::Path(ticket): axum::extract::Path<String>,
    request: axum::extract::Request,
) -> Response {
    use rubylight_protocol::clipboard_sync::MAX_FILE_CHUNK_BYTES;
    let perm = (1 << 16) | butterpollo_session::native::FILE_UPLOAD;
    let Ok(device) = active_clipboard_device(&h, &c, perm, true) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let err_hdr = request
        .headers()
        .get("x-file-transfer-error")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let result = if let Some(err_hdr) = err_hdr {
        Err(err_hdr)
    } else {
        match body_within(request.into_body(), MAX_FILE_CHUNK_BYTES).await {
            Ok(b) => Ok(b),
            Err(status) => return status.into_response(),
        }
    };
    match crate::stream::clipboard_blobs::CLIPBOARD_BLOBS
        .complete_chunk_ticket(&device, &ticket, result)
    {
        Ok(()) => StatusCode::OK.into_response(),
        Err("not_found") => StatusCode::NOT_FOUND.into_response(),
        Err("forbidden") => StatusCode::FORBIDDEN.into_response(),
        Err("too_large") => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Session, test_support::Fixture};
    use butterpollo_session::{multiclient::LAUNCH_OPTION, session::Role};

    #[test]
    fn clipboard_client_refuses_guest_without_full_access() {
        let f = Fixture::new();
        let client = f.client((1 << 17) | (1 << 16) | (1 << 25));
        let conn = f.connection(true);
        let mut args = Args::new();
        args.insert("type".into(), "text".into());

        // Guest session without KBM permission (or no matching guest record): refused.
        let mut guest_launch = f.launch(client.clone(), Role::Stream);
        guest_launch
            .options
            .insert(LAUNCH_OPTION.into(), "999".into());
        let guest_session = Session::new(guest_launch, Default::default());
        f.host
            .sessions
            .lock()
            .unwrap()
            .active
            .insert(guest_session.launch.id.clone(), guest_session);
        assert!(clipboard_client(&f.host, &conn, 1 << 17, &args).is_err());

        // Owner (non-guest) active session: permitted.
        f.host.sessions.lock().unwrap().active.clear();
        let _owner = f.session(client, Role::Stream);
        assert!(clipboard_client(&f.host, &conn, 1 << 17, &args).is_ok());
    }
}
