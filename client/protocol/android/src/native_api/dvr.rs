//! Stream DVR native API operations for Java (`dvr.status`, `dvr.clip`, `dvr.record`,
//! `dvr.clips`, `dvr.clips.delete`, and `dvr.clips.download`): queries DVR state, saves
//! replay clips, toggles recordings, pages saved clips, deletes clips, and streams MP4 clip
//! downloads to local files. [`super::request`] tries these before [`super::execute`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jint, jlong, jstring};
use serde::Deserialize;
use serde_json::json;

use super::{argument_error, error_envelope, ok};
use nightjar_core::http::native_api::dvr::{
    ClipList, ClipRequest, ClipSaved, DvrStatus, RecordAction, RecordRequest, RecordResult,
    valid_clip_id,
};
use nightjar_core::http::{Error, HostClient, HostClientCanceller};

const DEFAULT_CLIPS_PAGE: u32 = 50;
const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(75);
const PROGRESS_MIN_STEP_BYTES: u64 = 64 * 1024;

struct DownloadSlot {
    cancelled: Arc<AtomicBool>,
    canceller: Option<HostClientCanceller>,
    started: bool,
}

static NEXT_DOWNLOAD_ID: AtomicI64 = AtomicI64::new(1);
static DOWNLOADS: LazyLock<Mutex<HashMap<i64, DownloadSlot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Allocates a per-transfer cancellation slot for a streaming DVR clip download.
pub fn create_download() -> i64 {
    let id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);
    let mut map = DOWNLOADS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(
        id,
        DownloadSlot {
            cancelled: Arc::new(AtomicBool::new(false)),
            canceller: None,
            started: false,
        },
    );
    id
}

/// Cancels a single pending or in-flight DVR clip download without affecting other transfers.
pub fn cancel_download(transfer_id: i64) -> bool {
    let canceller = {
        let mut map = DOWNLOADS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = map.get(&transfer_id) else {
            return false;
        };
        slot.cancelled.store(true, Ordering::SeqCst);
        let canceller = slot.canceller.clone();
        if !slot.started {
            // Reclaim unstarted slots immediately so early-aborted callers never leak entries.
            map.remove(&transfer_id);
        }
        canceller
    };
    if let Some(canceller) = canceller {
        canceller.cancel();
    }
    true
}

/// Throttles byte progress callbacks so high-throughput downloads do not flood JNI.
struct ProgressThrottle {
    last_emit: Option<Instant>,
    last_done: u64,
    last_pct: u8,
}

impl ProgressThrottle {
    fn new() -> Self {
        Self {
            last_emit: None,
            last_done: 0,
            last_pct: 0,
        }
    }

    fn should_emit(&mut self, done: u64, total: u64, now: Instant) -> bool {
        let pct = done
            .saturating_mul(100)
            .checked_div(total)
            .map_or(0, |v| v.min(100) as u8);
        let finished = total > 0 && done >= total;
        let emit = match self.last_emit {
            None => done > 0 || total > 0,
            Some(prev) => {
                finished
                    || now.duration_since(prev) >= PROGRESS_THROTTLE_INTERVAL
                    || (total > 0
                        && pct != self.last_pct
                        && done.saturating_sub(self.last_done) >= PROGRESS_MIN_STEP_BYTES)
            }
        };
        if emit {
            self.last_emit = Some(now);
            self.last_done = done;
            self.last_pct = pct;
        }
        emit
    }
}

struct DownloadCleanupGuard(i64);

impl Drop for DownloadCleanupGuard {
    fn drop(&mut self) {
        let mut map = DOWNLOADS.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&self.0);
    }
}

/// Per-transfer streaming DVR download seam (testable without a live host).
pub trait DvrDownloadHost {
    fn canceller(&self) -> Option<HostClientCanceller> {
        None
    }

    fn download_dvr_clip_with_progress(
        &self,
        id: &str,
        dest: &Path,
        cancelled: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<u64, Error>;
}

impl DvrDownloadHost for HostClient {
    fn canceller(&self) -> Option<HostClientCanceller> {
        Some(HostClient::canceller(self))
    }

    fn download_dvr_clip_with_progress(
        &self,
        id: &str,
        dest: &Path,
        cancelled: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<u64, Error> {
        if cancelled.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        HostClient::download_dvr_clip(self, id, dest, progress)
    }
}

/// Runs one cancellable DVR clip download with throttled byte progress callbacks.
pub fn run_download<H: DvrDownloadHost>(
    transfer_id: i64,
    host: Result<H, Error>,
    id: &str,
    dest_path: &str,
    progress: &mut dyn FnMut(u64, u64),
) -> String {
    let _cleanup = DownloadCleanupGuard(transfer_id);
    if !valid_clip_id(id) {
        return argument_error(format!("dvr download: invalid clip id: {id}"));
    }
    let dest = dest_path.trim();
    if dest.is_empty() {
        return argument_error("dvr download: dest_path must not be empty".to_owned());
    }
    let Some(cancelled) = ({
        let mut map = DOWNLOADS.lock().unwrap_or_else(|e| e.into_inner());
        map.get_mut(&transfer_id).map(|slot| {
            slot.started = true;
            Arc::clone(&slot.cancelled)
        })
    }) else {
        return error_envelope(&Error::Cancelled);
    };
    if cancelled.load(Ordering::SeqCst) {
        return error_envelope(&Error::Cancelled);
    }
    let host = match host {
        Ok(host) => host,
        Err(error) => return error_envelope(&error),
    };
    if let Some(canceller) = host.canceller() {
        let already_cancelled = {
            let mut map = DOWNLOADS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = map.get_mut(&transfer_id) {
                slot.canceller = Some(canceller.clone());
                slot.cancelled.load(Ordering::SeqCst)
            } else {
                true
            }
        };
        if already_cancelled {
            canceller.cancel();
            return error_envelope(&Error::Cancelled);
        }
    }
    let mut throttle = ProgressThrottle::new();
    let mut report = |done: u64, total: u64| {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        if throttle.should_emit(done, total, Instant::now()) {
            progress(done, total);
        }
    };
    let result = host
        .download_dvr_clip_with_progress(id, Path::new(dest), &cancelled, &mut report)
        .map_err(|err| {
            if cancelled.load(Ordering::SeqCst) {
                Error::Cancelled
            } else {
                err
            }
        });
    ok(result.map(|bytes| json!({ "id": id, "path": dest, "bytes": bytes })))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_dvrDownloadCreate(
    _: JNIEnv,
    _: JClass,
) -> jlong {
    create_download()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_dvrDownloadCancel(
    _: JNIEnv,
    _: JClass,
    transfer_id: jlong,
) -> jboolean {
    if cancel_download(transfer_id) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_dvrDownloadRun(
    mut env: JNIEnv,
    _: JClass,
    transfer_id: jlong,
    address: JString,
    http_port: jint,
    https_port: jint,
    server_certificate_pem: JString,
    unique_id: JString,
    client_certificate_der: JByteArray,
    client_private_key_pkcs8: JByteArray,
    clip_id: JString,
    dest_path: JString,
    listener: JObject,
) -> jstring {
    let endpoint = super::endpoint(
        &mut env,
        &address,
        http_port,
        https_port,
        &server_certificate_pem,
        &unique_id,
        &client_certificate_der,
        &client_private_key_pkcs8,
    );
    let clip_id = super::string(&mut env, &clip_id).unwrap_or_default();
    let dest_path = super::string(&mut env, &dest_path).unwrap_or_default();
    // Use an unpooled per-transfer HostClient so cancelling this download never affects other calls.
    let host = match endpoint {
        Some(endpoint) => super::client(&endpoint),
        None => Err(Error::InvalidArgument(
            "missing or invalid host endpoint".into(),
        )),
    };
    let reply = {
        let mut progress = |done: u64, total: u64| {
            if listener.is_null() {
                return;
            }
            let args = [
                JValue::Long(i64::try_from(done).unwrap_or(i64::MAX)),
                JValue::Long(i64::try_from(total).unwrap_or(i64::MAX)),
            ];
            let called = env.with_local_frame(4, |env| {
                env.call_method(&listener, "onProgress", "(JJ)V", &args)
                    .map(|_| ())
            });
            if called.is_err() && env.exception_check().unwrap_or(false) {
                let _ = env.exception_describe();
                let _ = env.exception_clear();
            }
        };
        run_download(transfer_id, host, &clip_id, &dest_path, &mut progress)
    };
    match env.new_string(reply) {
        Ok(text) => text.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipsQuery {
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteClipArg {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadClipArg {
    id: String,
    dest_path: String,
}

/// The calls of `HostClient` Stream DVR makes, so dispatch is testable without a host.
pub trait DvrHost {
    fn dvr_status(&self) -> Result<DvrStatus, Error>;
    fn save_dvr_clip(&self, duration_secs: Option<u16>) -> Result<ClipSaved, Error>;
    fn dvr_record(&self, action: RecordAction) -> Result<RecordResult, Error>;
    fn dvr_clips(&self, limit: u32, cursor: Option<&str>) -> Result<ClipList, Error>;
    fn delete_dvr_clip(&self, id: &str) -> Result<(), Error>;
    fn download_dvr_clip(&self, id: &str, dest: &Path) -> Result<u64, Error>;
}

impl DvrHost for HostClient {
    fn dvr_status(&self) -> Result<DvrStatus, Error> {
        HostClient::dvr_status(self)
    }

    fn save_dvr_clip(&self, duration_secs: Option<u16>) -> Result<ClipSaved, Error> {
        HostClient::save_dvr_clip(self, duration_secs)
    }

    fn dvr_record(&self, action: RecordAction) -> Result<RecordResult, Error> {
        HostClient::dvr_record(self, action)
    }

    fn dvr_clips(&self, limit: u32, cursor: Option<&str>) -> Result<ClipList, Error> {
        HostClient::dvr_clips(self, limit, cursor)
    }

    fn delete_dvr_clip(&self, id: &str) -> Result<(), Error> {
        HostClient::delete_dvr_clip(self, id)
    }

    fn download_dvr_clip(&self, id: &str, dest: &Path) -> Result<u64, Error> {
        HostClient::download_dvr_clip(self, id, dest, |_, _| {})
    }
}

fn parse_delete_id(argument: &str) -> Result<String, String> {
    let trimmed = argument.trim();
    let id = if trimmed.starts_with('{') {
        serde_json::from_str::<DeleteClipArg>(trimmed)
            .map_err(|e| format!("dvr delete: {e}"))?
            .id
    } else {
        trimmed.to_owned()
    };
    if !valid_clip_id(&id) {
        return Err(format!("dvr delete: invalid clip id: {id}"));
    }
    Ok(id)
}

/// The envelope for a Stream DVR operation, or `None` for any other.
pub fn execute(host: &dyn DvrHost, op: &str, argument: &str) -> Option<String> {
    Some(match op {
        "dvr.status" => ok(host.dvr_status()),
        "dvr.clip" => {
            let trimmed = argument.trim();
            let req = if trimmed.is_empty() {
                Ok(ClipRequest::default())
            } else {
                serde_json::from_str::<ClipRequest>(trimmed)
            };
            match req {
                Ok(req) => ok(host.save_dvr_clip(req.duration_secs)),
                Err(e) => argument_error(format!("dvr clip: {e}")),
            }
        }
        "dvr.record" => match serde_json::from_str::<RecordRequest>(argument) {
            Ok(req) => ok(host.dvr_record(req.action)),
            Err(e) => argument_error(format!("dvr record: {e}")),
        },
        "dvr.clips" => {
            let trimmed = argument.trim();
            let query = if trimmed.is_empty() {
                Ok(ClipsQuery::default())
            } else {
                serde_json::from_str::<ClipsQuery>(trimmed)
            };
            match query {
                Ok(query) => ok(host.dvr_clips(
                    query.limit.unwrap_or(DEFAULT_CLIPS_PAGE),
                    query.cursor.as_deref(),
                )),
                Err(e) => argument_error(format!("dvr clips: {e}")),
            }
        }
        "dvr.clips.delete" => match parse_delete_id(argument) {
            Ok(id) => ok(host
                .delete_dvr_clip(&id)
                .map(|()| json!({ "deleted": true, "id": id }))),
            Err(message) => argument_error(message),
        },
        "dvr.clips.download" => match serde_json::from_str::<DownloadClipArg>(argument) {
            Ok(req) if !valid_clip_id(&req.id) => {
                argument_error(format!("dvr download: invalid clip id: {}", req.id))
            }
            Ok(req) if req.dest_path.trim().is_empty() => {
                argument_error("dvr download: dest_path must not be empty".to_owned())
            }
            Ok(req) => {
                let dest = req.dest_path.trim().to_owned();
                ok(host
                    .download_dvr_clip(&req.id, Path::new(&dest))
                    .map(|bytes| json!({ "id": req.id, "path": dest, "bytes": bytes })))
            }
            Err(e) => argument_error(format!("dvr download: {e}")),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_core::http::native_api::error::{ApiError, ErrorCode};
    use std::sync::Mutex;

    const STATUS: &str = include_str!("../../../native-api/tests/fixtures/dvr.json");
    const RECORD: &str = include_str!("../../../native-api/tests/fixtures/dvr_record.json");
    const CLIPS: &str = include_str!("../../../native-api/tests/fixtures/dvr_clips.json");

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        refuse_delete: bool,
    }

    impl DvrHost for Fake {
        fn dvr_status(&self) -> Result<DvrStatus, Error> {
            self.calls.lock().unwrap().push("status".into());
            Ok(serde_json::from_str(STATUS).unwrap())
        }

        fn save_dvr_clip(&self, duration_secs: Option<u16>) -> Result<ClipSaved, Error> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("clip:{duration_secs:?}"));
            let rec: RecordResult = serde_json::from_str(RECORD).unwrap();
            Ok(ClipSaved {
                clip: rec.clip.unwrap(),
            })
        }

        fn dvr_record(&self, action: RecordAction) -> Result<RecordResult, Error> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("record:{action:?}"));
            Ok(serde_json::from_str(RECORD).unwrap())
        }

        fn dvr_clips(&self, limit: u32, cursor: Option<&str>) -> Result<ClipList, Error> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("clips:{limit}:{cursor:?}"));
            Ok(serde_json::from_str(CLIPS).unwrap())
        }

        fn delete_dvr_clip(&self, id: &str) -> Result<(), Error> {
            self.calls.lock().unwrap().push(format!("delete:{id}"));
            if self.refuse_delete {
                return Err(Error::Api {
                    status: ErrorCode::HostControlRequired.status(),
                    error: Box::new(ApiError::new(
                        ErrorCode::HostControlRequired,
                        "Deleting clips requires Host control.",
                    )),
                });
            }
            Ok(())
        }

        fn download_dvr_clip(&self, id: &str, dest: &Path) -> Result<u64, Error> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("download:{id}:{}", dest.display()));
            Ok(12_345)
        }
    }

    fn parse(envelope: Option<String>) -> serde_json::Value {
        serde_json::from_str(&envelope.expect("a DVR operation")).unwrap()
    }

    #[test]
    fn dispatches_dvr_clips_delete_and_download_and_validates_inputs() {
        let fake = Fake::default();
        let clip_id = "20261126-120000-replay-ab12";

        let status = parse(execute(&fake, "dvr.status", ""));
        assert_eq!(status["ok"]["state"], "armed");

        let saved = parse(execute(&fake, "dvr.clip", r#"{"duration_secs":30}"#));
        assert_eq!(saved["ok"]["clip"]["kind"], "manual");

        let rec = parse(execute(&fake, "dvr.record", r#"{"action":"stop"}"#));
        assert_eq!(rec["ok"]["status"]["container"], "mp4");

        let list = parse(execute(&fake, "dvr.clips", r#"{"limit":25,"cursor":"c1"}"#));
        assert_eq!(list["ok"]["clips"].as_array().unwrap().len(), 2);

        let deleted = parse(execute(
            &fake,
            "dvr.clips.delete",
            &format!(r#"{{"id":"{clip_id}"}}"#),
        ));
        assert_eq!(deleted["ok"]["deleted"], true);
        assert_eq!(deleted["ok"]["id"], clip_id);

        let deleted_bare = parse(execute(&fake, "dvr.clips.delete", clip_id));
        assert_eq!(deleted_bare["ok"]["deleted"], true);

        let downloaded = parse(execute(
            &fake,
            "dvr.clips.download",
            &format!(r#"{{"id":"{clip_id}","dest_path":"/tmp/clip.mp4"}}"#),
        ));
        assert_eq!(downloaded["ok"]["bytes"], 12_345);
        assert_eq!(downloaded["ok"]["path"], "/tmp/clip.mp4");

        // Invalid / path-traversal clip IDs and bad payloads fail before reaching HostClient.
        for (op, bad) in [
            ("dvr.clip", r#"{"seconds":10}"#),
            ("dvr.record", r#"{"action":"pause"}"#),
            ("dvr.clips", r#"{"extra":true}"#),
            ("dvr.clips.delete", "../secret.mp4"),
            ("dvr.clips.delete", r#"{"id":"short"}"#),
            (
                "dvr.clips.delete",
                r#"{"id":"20261126-120000-replay-ab12","x":1}"#,
            ),
            (
                "dvr.clips.download",
                r#"{"id":"../evil","dest_path":"/tmp/a.mp4"}"#,
            ),
            (
                "dvr.clips.download",
                r#"{"id":"20261126-120000-replay-ab12","dest_path":"  "}"#,
            ),
            (
                "dvr.clips.download",
                r#"{"id":"20261126-120000-replay-ab12"}"#,
            ),
        ] {
            let reply = parse(execute(&fake, op, bad));
            assert_eq!(reply["error"]["kind"], "invalid_argument", "{op} {bad}");
        }
        assert_eq!(fake.calls.lock().unwrap().len(), 7);

        let refused = Fake {
            refuse_delete: true,
            ..Fake::default()
        };
        let reply = parse(execute(&refused, "dvr.clips.delete", clip_id));
        assert_eq!(reply["error"]["code"], "host_control_required");
        assert_eq!(reply["error"]["http_status"], 403);
        assert!(execute(&fake, "session", "").is_none());
    }

    struct ProgressFake {
        chunks: Vec<(u64, u64)>,
        cancel_after_chunk: Option<(usize, i64)>,
    }

    impl DvrDownloadHost for ProgressFake {
        fn download_dvr_clip_with_progress(
            &self,
            _id: &str,
            _dest: &Path,
            cancelled: &AtomicBool,
            progress: &mut dyn FnMut(u64, u64),
        ) -> Result<u64, Error> {
            let mut last = 0;
            for (idx, &(done, total)) in self.chunks.iter().enumerate() {
                if cancelled.load(Ordering::SeqCst) {
                    return Err(Error::Cancelled);
                }
                progress(done, total);
                last = done;
                if let Some((at, tid)) = self.cancel_after_chunk
                    && idx == at
                {
                    cancel_download(tid);
                }
            }
            if cancelled.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            Ok(last)
        }
    }

    #[test]
    fn download_forwards_throttled_progress_and_supports_per_transfer_cancel() {
        let clip_id = "20261126-120000-replay-ab12";

        // 1. Throttled progress forwards first sample, large steps, and completion.
        let tid = create_download();
        let host = ProgressFake {
            chunks: vec![
                (16_384, 1_000_000),
                (32_768, 1_000_000),
                (500_000, 1_000_000),
                (1_000_000, 1_000_000),
            ],
            cancel_after_chunk: None,
        };
        let mut updates = Vec::new();
        let reply: serde_json::Value = serde_json::from_str(&run_download(
            tid,
            Ok(host),
            clip_id,
            "/tmp/clip.mp4",
            &mut |done, total| updates.push((done, total)),
        ))
        .unwrap();
        assert_eq!(reply["ok"]["bytes"], 1_000_000);
        assert_eq!(updates.first().copied(), Some((16_384, 1_000_000)));
        assert_eq!(updates.last().copied(), Some((1_000_000, 1_000_000)));
        assert!(
            updates.len() < 4,
            "tiny back-to-back chunk should be throttled: {updates:?}"
        );
        assert!(
            !cancel_download(tid),
            "completed transfer slot must be cleaned up"
        );

        // 2. Cancelling before run starts reclaims the slot immediately (no leak if run_download is skipped)
        //    and a subsequent run_download still returns cancelled immediately.
        let pre_tid = create_download();
        assert!(cancel_download(pre_tid));
        assert!(
            !cancel_download(pre_tid),
            "unstarted cancelled slot must be reclaimed immediately without waiting for run_download"
        );
        let mut pre_updates = Vec::new();
        let pre_reply: serde_json::Value = serde_json::from_str(&run_download(
            pre_tid,
            Ok(ProgressFake {
                chunks: vec![(100, 200)],
                cancel_after_chunk: None,
            }),
            clip_id,
            "/tmp/clip.mp4",
            &mut |d, t| pre_updates.push((d, t)),
        ))
        .unwrap();
        assert_eq!(pre_reply["error"]["kind"], "cancelled");
        assert!(pre_updates.is_empty());

        // 3. Cancelling mid-download stops transfer cleanly and cleans up slot.
        let mid_tid = create_download();
        let mut mid_updates = Vec::new();
        let mid_reply: serde_json::Value = serde_json::from_str(&run_download(
            mid_tid,
            Ok(ProgressFake {
                chunks: vec![(200_000, 1_000_000), (600_000, 1_000_000)],
                cancel_after_chunk: Some((0, mid_tid)),
            }),
            clip_id,
            "/tmp/clip.mp4",
            &mut |d, t| mid_updates.push((d, t)),
        ))
        .unwrap();
        assert_eq!(mid_reply["error"]["kind"], "cancelled");
        assert_eq!(mid_updates, vec![(200_000, 1_000_000)]);
        assert!(!cancel_download(mid_tid));
    }
}
