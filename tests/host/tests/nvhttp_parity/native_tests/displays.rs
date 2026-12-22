//! Parity tests for `GET /api/native/v1/session/displays` and
//! `POST /api/native/v1/session/displays/switch`.
use super::*;
use butterpollo_config::config::Config;
use butterpollo_input_policy::input::KEYBOARD_PERMISSION;
use butterpollo_stream::{
    display_session::{
        MonitorOverride,
        test_support::{active_output, retained_output},
    },
    stream::reconnect_harness::Fixture as ReconnectFixture,
};
use rubylight_native_api::monitor_switch::StreamDisplaysResponse;
use std::sync::atomic::Ordering;

fn with_displays(perm: u32, displays: &[&str]) -> (Setup, Arc<ReconnectFixture>) {
    let setup = Setup::with(perm);
    let fixture = Arc::new(ReconnectFixture::default());
    *fixture.monitor_displays.lock().unwrap() =
        displays.iter().map(|&name| name.to_owned()).collect();
    setup.f.host.set_reconnect_fixture(fixture.clone());
    (setup, fixture)
}

async fn switch_display(s: &Setup, conn: &Connection, body: &str) -> Reply {
    send(
        &s.f,
        true,
        conn,
        "POST",
        &format!("{PREFIX}/session/displays/switch"),
        Some("application/json"),
        body.as_bytes().to_vec(),
    )
    .await
}

#[tokio::test]
async fn monitor_switch_displays_enforces_permissions_and_lists_canonical_order() {
    // List-only device is not advertised `session.monitor_switch` and gets 403 on GET.
    let (list_only, _) = with_displays(LIST, &[r"\\.\DISPLAY2", r"\\.\DISPLAY1"]);
    let caps: Capabilities =
        serde_json::from_slice(&list_only.get("/capabilities").await.body).unwrap();
    assert!(!caps.features.iter().any(|f| f == "session.monitor_switch"));
    list_only
        .get("/session/displays")
        .await
        .assert_error(403, "permission_required");

    // Viewer is advertised the capability, gets canonical display ordering with no-store,
    // sees eligible=false without a Launch permission / stream, and gets 403 on POST switch.
    let (viewer, _) = with_displays(
        LIST | VIEW_BIT,
        &[r"\\.\DISPLAY10", r"\\.\DISPLAY2", r"\\.\DISPLAY1"],
    );
    let caps: Capabilities =
        serde_json::from_slice(&viewer.get("/capabilities").await.body).unwrap();
    assert!(caps.features.iter().any(|f| f == "session.monitor_switch"));

    let reply = viewer.get("/session/displays").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    let listed: StreamDisplaysResponse = serde_json::from_slice(&reply.body).unwrap();
    assert!(!listed.eligible);
    assert_eq!(listed.current_display, None);
    assert_eq!(listed.prepared_display, None);
    let names: Vec<&str> = listed.displays.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, [r"\\.\DISPLAY1", r"\\.\DISPLAY2", r"\\.\DISPLAY10"]);
    let indices: Vec<u8> = listed.displays.iter().map(|d| d.index).collect();
    assert_eq!(indices, [1, 2, 3]);

    switch_display(&viewer, &viewer.connection, r#"{"name":"\\\\.\\DISPLAY2"}"#)
        .await
        .assert_error(403, "permission_required");
}

#[tokio::test]
async fn monitor_switch_applies_override_updates_followers_and_enforces_guardrails() {
    let (s, _) = with_displays(
        ALL | KEYBOARD_PERMISSION,
        &[r"\\.\DISPLAY2", r"\\.\DISPLAY1", r"\\.\DISPLAY3"],
    );

    // Validation and idle refusal before any stream starts.
    switch_display(&s, &s.connection, r#"{"name":"\\\\.\\DISPLAY2","extra":1}"#)
        .await
        .assert_error(400, "invalid_request");
    switch_display(&s, &s.connection, r#"{"name":"   "}"#)
        .await
        .assert_error(400, "invalid_request");
    switch_display(&s, &s.connection, r#"{"name":"\\\\.\\DISPLAY2"}"#)
        .await
        .assert_error(409, "no_session");

    // Start an owned stream + a guest follower + an unrelated RemoteMonitor session.
    s.run_game();
    let owner = s.stream_as(s.client.clone());
    *owner.output.write().unwrap() = r"\\.\DISPLAY1".into();

    let guest_conn = other_device(&s.f, ALL | KEYBOARD_PERMISSION, false);
    let guest_client = s
        .host()
        .paired
        .read()
        .unwrap()
        .clients
        .iter()
        .find(|c| c.uuid == "other-device")
        .unwrap()
        .clone();
    let mut guest_launch = s.f.launch(guest_client.clone(), Role::Stream);
    guest_launch.options.insert(
        butterpollo_session::multiclient::LAUNCH_OPTION.into(),
        "1".into(),
    );
    let guest = Session::new(guest_launch.clone(), Default::default());
    *guest.output.write().unwrap() = r"\\.\DISPLAY1".into();
    s.host()
        .sessions
        .lock()
        .unwrap()
        .active
        .insert(guest_launch.id.clone(), guest.clone());

    let mut remote_client = s.client.clone();
    remote_client.uuid = "remote-only".into();
    let remote = s.f.session(remote_client, Role::RemoteMonitor);
    *remote.output.write().unwrap() = r"\\.\DISPLAY1".into();

    // Before display setup publishes eligibility, GET reports eligible=false and POST refuses 422.
    let before: StreamDisplaysResponse =
        serde_json::from_slice(&s.get("/session/displays").await.body).unwrap();
    assert!(!before.eligible);
    switch_display(&s, &s.connection, r#"{"name":"\\\\.\\DISPLAY2"}"#)
        .await
        .assert_error(422, "not_writable");

    // Bind a shared MonitorOverride + Ready target (mirroring stream/video/setup.rs).
    let shared = Arc::new(MonitorOverride::default());
    let owner_prep = active_output(s.host(), &Config::default(), r"\\.\DISPLAY1");
    let ready = owner_prep.display.clone();
    let guest_ready = retained_output(s.host(), &Config::default(), r"\\.\DISPLAY1");
    let owner_gen = ready.bind_monitor_override(shared.clone(), true).unwrap();
    guest_ready.bind_monitor_override(shared.clone(), false);
    owner
        .monitor_switch_generation
        .store(owner_gen, Ordering::Release);
    owner.monitor_switch_eligible.store(true, Ordering::Release);
    s.host()
        .monitor_targets
        .lock()
        .unwrap()
        .insert(owner.launch.id.clone(), Arc::downgrade(&ready));

    // Guest cannot switch monitors (409 not_session_owner), even with Launch + Keyboard.
    switch_display(&s, &guest_conn, r#"{"name":"\\\\.\\DISPLAY2"}"#)
        .await
        .assert_error(409, "not_session_owner");

    // Unknown display fails with 404 not_found.
    switch_display(&s, &s.connection, r#"{"name":"\\\\.\\DISPLAY9"}"#)
        .await
        .assert_error(404, "not_found");

    // Owner sees eligible=true and switches live to DISPLAY2; guest follows, remote stays put.
    let eligible: StreamDisplaysResponse =
        serde_json::from_slice(&s.get("/session/displays").await.body).unwrap();
    assert!(eligible.eligible);
    assert_eq!(eligible.current_display.as_deref(), Some(r"\\.\DISPLAY1"));
    assert_eq!(eligible.prepared_display.as_deref(), Some(r"\\.\DISPLAY1"));
    assert!(eligible.displays[0].current && !eligible.displays[1].current);

    let switched = switch_display(&s, &s.connection, r#"{"name":"\\\\.\\DISPLAY2"}"#).await;
    assert_eq!(switched.status, StatusCode::OK, "{}", switched.text());
    assert_eq!(switched.headers[header::CACHE_CONTROL], "no-store");
    let body: StreamDisplaysResponse = serde_json::from_slice(&switched.body).unwrap();
    assert_eq!(body.current_display.as_deref(), Some(r"\\.\DISPLAY2"));
    assert_eq!(body.prepared_display.as_deref(), Some(r"\\.\DISPLAY1"));
    assert!(!body.displays[0].current && body.displays[1].current);
    assert!(ready.has_monitor_override());
    assert_eq!(ready.output(), r"\\.\DISPLAY2");
    assert_eq!(guest_ready.output(), r"\\.\DISPLAY2");
    assert_eq!(*owner.output.read().unwrap(), r"\\.\DISPLAY2");
    assert_eq!(*guest.output.read().unwrap(), r"\\.\DISPLAY2");
    assert_eq!(*remote.output.read().unwrap(), r"\\.\DISPLAY1");

    // Switching back to the prepared display (case-insensitively) clears the override cleanly.
    let restored = switch_display(&s, &s.connection, r#"{"name":"\\\\.\\display1"}"#).await;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.text());
    let restored_body: StreamDisplaysResponse = serde_json::from_slice(&restored.body).unwrap();
    assert_eq!(
        restored_body.current_display.as_deref(),
        Some(r"\\.\DISPLAY1")
    );
    assert!(!ready.has_monitor_override());
    assert_eq!(ready.output(), r"\\.\DISPLAY1");
    assert_eq!(*owner.output.read().unwrap(), r"\\.\DISPLAY1");
    assert_eq!(*guest.output.read().unwrap(), r"\\.\DISPLAY1");

    // Once the active owner preparation drops, an in-flight switch fails cleanly without resurrecting the override.
    drop(owner_prep);
    switch_display(&s, &s.connection, r#"{"name":"\\\\.\\DISPLAY3"}"#)
        .await
        .assert_error(409, "session_busy");
    assert!(!shared.is_set());
    assert!(!ready.has_monitor_override());
}
