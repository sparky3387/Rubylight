//! Parity tests for `GET /api/native/v1/dvr/clips/{id}/content` (streaming download +
//! RFC-9110 byte ranges + path-traversal rejection) and `DELETE /api/native/v1/dvr/clips/{id}`.
use super::*;
use butterpollo_stream::dvr_store;

async fn get_content(s: &Setup, id: &str, range: Option<&str>) -> Reply {
    let mut request = Request::builder()
        .method("GET")
        .uri(format!("{PREFIX}/dvr/clips/{id}/content"));
    if let Some(range) = range {
        request = request.header(header::RANGE, range);
    }
    let response = nvhttp::router_with(s.f.host.clone(), true, Some(native_api::router()))
        .layer(Extension(s.connection.clone()))
        .layer(Extension(butterpollo_stream::tls::ConnectionEnd::default()))
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: to_bytes(body, 1 << 20).await.unwrap().to_vec(),
    }
}

#[tokio::test]
async fn dvr_clip_download_enforces_permissions_validates_id_and_supports_byte_ranges() {
    let clip_id = "20261126-120000-replay-ab12";
    let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    // List-only device is not advertised `stream.dvr.download` and gets 403 on GET content.
    let list_only = Setup::with(LIST);
    let caps: Capabilities =
        serde_json::from_slice(&list_only.get("/capabilities").await.body).unwrap();
    assert!(!caps.features.iter().any(|f| f == "stream.dvr.download"));
    get_content(&list_only, clip_id, None)
        .await
        .assert_error(403, "permission_required");

    // Viewer is advertised `stream.dvr.download`.
    let viewer = Setup::with(LIST | VIEW_BIT);
    let caps: Capabilities =
        serde_json::from_slice(&viewer.get("/capabilities").await.body).unwrap();
    assert!(caps.features.iter().any(|f| f == "stream.dvr.download"));

    // Seed a clip MP4 on disk in the host's clips folder, plus an outside file to verify zero traversal.
    let clips_dir =
        dvr_store::clips_dir(&viewer.host().config_path, &viewer.host().config_snapshot());
    std::fs::create_dir_all(&clips_dir).unwrap();
    std::fs::write(dvr_store::video_path(&clips_dir, clip_id), payload).unwrap();
    std::fs::write(
        clips_dir.parent().unwrap().join("outside-secret.mp4"),
        b"SECRET",
    )
    .unwrap();

    // Invalid and traversal clip IDs are rejected with 400 invalid_name without touching disk.
    for bad in ["short", "..%2Foutside-secret", "bad.clip.id"] {
        get_content(&viewer, bad, None)
            .await
            .assert_error(400, "invalid_name");
    }

    // Missing valid clip returns 404 not_found with Cache-Control: no-store.
    let missing = get_content(&viewer, "20261126-120000-replay-ffff", None).await;
    assert_eq!(missing.headers[header::CACHE_CONTROL], "no-store");
    missing.assert_error(404, "not_found");

    // Full download returns 200 OK with exact headers and body.
    let full = get_content(&viewer, clip_id, None).await;
    assert_eq!(full.status, StatusCode::OK);
    assert_eq!(full.headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(full.headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(full.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        full.headers[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"{clip_id}.mp4\"")
    );
    assert_eq!(
        full.headers[header::CONTENT_LENGTH],
        payload.len().to_string()
    );
    assert_eq!(full.body, payload);

    // RFC-9110 explicit byte range returns 206 Partial Content with exact slice.
    let partial = get_content(&viewer, clip_id, Some("bytes=10-19")).await;
    assert_eq!(partial.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(partial.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(partial.headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(
        partial.headers[header::CONTENT_RANGE],
        format!("bytes 10-19/{}", payload.len())
    );
    assert_eq!(partial.headers[header::CONTENT_LENGTH], "10");
    assert_eq!(partial.body, &payload[10..=19]);

    // Suffix byte range returns the last 6 bytes.
    let suffix = get_content(&viewer, clip_id, Some("bytes=-6")).await;
    assert_eq!(suffix.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(suffix.body, &payload[payload.len() - 6..]);

    // Out-of-bounds range returns 416 Range Not Satisfiable with Content-Range: bytes */<len>.
    let oob = get_content(&viewer, clip_id, Some("bytes=9999-")).await;
    assert_eq!(oob.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(oob.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        oob.headers[header::CONTENT_RANGE],
        format!("bytes */{}", payload.len())
    );

    // DELETE requires Host control; once granted, removes the clip so download returns 404.
    api(
        &viewer.f,
        &viewer.connection,
        "DELETE",
        &format!("/dvr/clips/{clip_id}"),
    )
    .await
    .assert_error(403, "host_control_required");

    viewer.host_control(true);
    let deleted = api(
        &viewer.f,
        &viewer.connection,
        "DELETE",
        &format!("/dvr/clips/{clip_id}"),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(deleted.headers[header::CACHE_CONTROL], "no-store");

    get_content(&viewer, clip_id, None)
        .await
        .assert_error(404, "not_found");
}
