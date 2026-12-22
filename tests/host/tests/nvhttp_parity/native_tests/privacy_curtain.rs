//! Parity tests for `GET` and `POST /api/native/v1/session/privacy-curtain`.
use super::*;
use rubylight_native_api::privacy_curtain::{PrivacyCurtainMode, PrivacyCurtainStatus};

async fn toggle(s: &Setup, body: &str) -> Reply {
    send(
        &s.f,
        true,
        &s.connection,
        "POST",
        &format!("{PREFIX}/session/privacy-curtain"),
        Some("application/json"),
        body.as_bytes().to_vec(),
    )
    .await
}

#[tokio::test]
async fn privacy_curtain_status_matches_fixture_and_enforces_permissions() {
    // List-only device is not advertised the capability and gets 403 on GET.
    let list_only = Setup::with(LIST);
    let caps: Capabilities =
        serde_json::from_slice(&list_only.get("/capabilities").await.body).unwrap();
    assert!(!caps.features.iter().any(|f| f == "session.privacy_curtain"));
    list_only
        .get("/session/privacy-curtain")
        .await
        .assert_error(403, "permission_required");

    // Viewer is advertised the capability, reads exact fixture shape with Cache-Control: no-store,
    // and gets 403 when attempting to POST toggle without LAUNCH permission.
    let viewer = Setup::with(LIST | VIEW_BIT);
    let caps: Capabilities =
        serde_json::from_slice(&viewer.get("/capabilities").await.body).unwrap();
    assert!(caps.features.iter().any(|f| f == "session.privacy_curtain"));

    let reply = viewer.get("/session/privacy-curtain").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    let expected: PrivacyCurtainStatus = serde_json::from_str(include_str!(
        "../../../../../client/protocol/native-api/tests/fixtures/privacy_curtain.json"
    ))
    .unwrap();
    let actual: PrivacyCurtainStatus = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(actual, expected);

    toggle(&viewer, r#"{"mode":"blank"}"#)
        .await
        .assert_error(403, "permission_required");

    // Launcher gets 400 invalid_request on unknown fields. Without owning a session or
    // Host control it cannot move the physical monitors' curtain (409 not_session_owner);
    // with Host control the toggle goes through.
    let launcher = Setup::new();
    toggle(&launcher, r#"{"mode":"blank","extra":1}"#)
        .await
        .assert_error(400, "invalid_request");
    toggle(&launcher, r#"{"mode":"blank"}"#)
        .await
        .assert_error(409, "not_session_owner");
    launcher.host_control(true);

    let ok = toggle(&launcher, r#"{"mode":"off"}"#).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    assert_eq!(ok.headers[header::CACHE_CONTROL], "no-store");
    let status: PrivacyCurtainStatus = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(status.mode, PrivacyCurtainMode::Off);
    assert!(!status.active);
}
