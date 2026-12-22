//! Stream DVR's native calls against the mock host of `http_api/native_api.rs`: the state, a clip,
//! a recording's stop, the clip list, clip deletion, and streaming clip downloads.

use super::*;

#[test]
fn stream_dvr_reads_the_state_saves_records_and_lists_clips() {
    use nightjar_core::http::native_api::dvr::{ClipList, DvrState, RecordAction, RecordResult};
    let host = serve(|method, path, body| match (method, path) {
        ("GET", "/api/native/v1/dvr") => (200, fixture("dvr")),
        ("POST", "/api/native/v1/dvr/clip") if body == b"{}" => {
            let clip: RecordResult = serde_json::from_str(&fixture("dvr_record")).unwrap();
            (200, json!({ "clip": clip.clip }).to_string())
        }
        ("POST", "/api/native/v1/dvr/clip") => (409, error_body(ErrorCode::DvrRefused, "pyrowave")),
        ("POST", "/api/native/v1/dvr/record") => (200, fixture("dvr_record")),
        ("GET", "/api/native/v1/dvr/clips") => (200, fixture("dvr_clips")),
        other => (404, error_body(ErrorCode::NotFound, &format!("{other:?}"))),
    });
    let client = paired_client(&host);
    let status = client.dvr_status().unwrap();
    assert_eq!(
        (status.state, status.ring_capacity_secs),
        (DvrState::Armed, 60)
    );
    let saved = client.save_dvr_clip(None).unwrap();
    assert_eq!(saved.clip.id, "20261125-210455-manual-9c01");
    match client.save_dvr_clip(Some(30)) {
        Err(Error::Api { status: 409, error }) => assert_eq!(error.code, ErrorCode::DvrRefused),
        other => panic!("{other:?}"),
    }
    let stopped = client.dvr_record(RecordAction::Stop).unwrap();
    assert!(stopped.clip.is_some());
    let list: ClipList = client.dvr_clips(500, Some("a b")).unwrap();
    assert_eq!(list, serde_json::from_str(&fixture("dvr_clips")).unwrap());

    let seen = host.seen.lock().unwrap();
    let bodies: Vec<Value> = seen
        .iter()
        .filter(|s| s.method == "POST")
        .map(|s| serde_json::from_slice(&s.body).unwrap())
        .collect();
    assert_eq!(
        bodies,
        [
            json!({}),
            json!({ "duration_secs": 30 }),
            json!({ "action": "stop" })
        ]
    );
    let clips = seen.last().unwrap();
    assert!(
        clips.query.starts_with("limit=200&cursor=a%20b"),
        "{}",
        clips.query
    );
}

#[test]
fn stream_dvr_deletes_and_streams_clip_downloads_with_validation() {
    let clip_id = "20261126-120000-replay-ab12";
    let missing_id = "20261126-120000-replay-0000";
    let refused_id = "20261126-120000-replay-9999";
    let payload = "ftypisom-streamed-clip-payload-".repeat(2048);
    let payload_len = payload.len() as u64;
    let payload_clone = payload.clone();

    let host = serve(move |method, path, _| match (method, path) {
        ("DELETE", p) if p == format!("/api/native/v1/dvr/clips/{clip_id}") => (204, String::new()),
        ("DELETE", p) if p == format!("/api/native/v1/dvr/clips/{refused_id}") => (
            403,
            error_body(ErrorCode::HostControlRequired, "Need Host control."),
        ),
        ("DELETE", p) if p == format!("/api/native/v1/dvr/clips/{missing_id}") => {
            (404, error_body(ErrorCode::NotFound, "No such clip."))
        }
        ("GET", p) if p == format!("/api/native/v1/dvr/clips/{clip_id}/content") => {
            (200, payload_clone.clone())
        }
        ("GET", p) if p == format!("/api/native/v1/dvr/clips/{missing_id}/content") => {
            (404, error_body(ErrorCode::NotFound, "No such clip."))
        }
        other => (404, error_body(ErrorCode::NotFound, &format!("{other:?}"))),
    });
    let client = paired_client(&host);

    // Invalid / traversal clip IDs are refused locally before opening a socket.
    let tmp_dir = std::env::temp_dir().join(format!("nightjar-dvr-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let bad_dest = tmp_dir.join("bad.mp4");
    for bad in ["../secret", "short", "20261126/replay-ab12"] {
        assert!(matches!(
            client.delete_dvr_clip(bad),
            Err(Error::InvalidArgument(_))
        ));
        assert!(matches!(
            client.download_dvr_clip(bad, &bad_dest, |_, _| {}),
            Err(Error::InvalidArgument(_))
        ));
    }
    assert!(host.seen.lock().unwrap().is_empty());
    assert!(!bad_dest.exists());

    // Delete: 204 succeeds, 403 / 404 preserve ErrorCode and status.
    client.delete_dvr_clip(clip_id).unwrap();
    match client.delete_dvr_clip(refused_id) {
        Err(Error::Api { status: 403, error }) => {
            assert_eq!(error.code, ErrorCode::HostControlRequired);
        }
        other => panic!("{other:?}"),
    }
    match client.delete_dvr_clip(missing_id) {
        Err(Error::Api { status: 404, error }) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("{other:?}"),
    }

    // Download streams into a temp file and renames atomically with monotonic progress.
    let dest = tmp_dir.join("saved.mp4");
    let mut updates = Vec::new();
    let written = client
        .download_dvr_clip(clip_id, &dest, |done, total| updates.push((done, total)))
        .unwrap();
    assert_eq!(written, payload_len);
    assert_eq!(std::fs::read(&dest).unwrap(), payload.as_bytes());
    assert_eq!(updates.first().copied(), Some((0, payload_len)));
    assert_eq!(updates.last().copied(), Some((payload_len, payload_len)));
    assert!(
        updates.windows(2).all(|w| w[0].0 <= w[1].0),
        "progress must be monotonic: {updates:?}"
    );

    // Downloading again to the same non-.part path fails without overwriting existing file;
    // `download_dvr_clip_unique` publishes to a sibling suffix while keeping `dest` intact.
    std::fs::write(&dest, b"existing-user-clip").unwrap();
    match client.download_dvr_clip(clip_id, &dest, |_, _| {}) {
        Err(Error::Io(err)) => assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists),
        other => panic!("expected AlreadyExists, got {other:?}"),
    }
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing-user-clip");
    let (unique_path, unique_written) = client
        .download_dvr_clip_unique(clip_id, &dest, |_, _| {})
        .unwrap();
    assert_eq!(unique_written, payload_len);
    assert_eq!(unique_path, tmp_dir.join("saved (2).mp4"));
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing-user-clip");
    assert_eq!(std::fs::read(&unique_path).unwrap(), payload.as_bytes());

    // Failed download returns API error and leaves no partial file behind.
    let missing_dest = tmp_dir.join("missing.mp4");
    match client.download_dvr_clip(missing_id, &missing_dest, |_, _| {}) {
        Err(Error::Api { status: 404, error }) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("{other:?}"),
    }
    assert!(!missing_dest.exists());
    let leftover_parts: Vec<_> = std::fs::read_dir(&tmp_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
        .collect();
    assert!(leftover_parts.is_empty(), "{leftover_parts:?}");

    let _ = std::fs::remove_dir_all(&tmp_dir);

    let seen = host.seen.lock().unwrap();
    let requests: Vec<_> = seen
        .iter()
        .map(|s| format!("{} {}", s.method, s.path))
        .collect();
    assert_eq!(
        requests,
        [
            format!("DELETE /api/native/v1/dvr/clips/{clip_id}"),
            format!("DELETE /api/native/v1/dvr/clips/{refused_id}"),
            format!("DELETE /api/native/v1/dvr/clips/{missing_id}"),
            format!("GET /api/native/v1/dvr/clips/{clip_id}/content"),
            format!("GET /api/native/v1/dvr/clips/{clip_id}/content"),
            format!("GET /api/native/v1/dvr/clips/{clip_id}/content"),
            format!("GET /api/native/v1/dvr/clips/{missing_id}/content"),
        ]
    );
}
