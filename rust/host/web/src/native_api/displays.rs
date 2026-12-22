//! `GET /session/displays` and `POST /session/displays/switch`: list active host displays and
//! switch an eligible active stream's captured monitor live, following the same eligibility
//! (`monitor_switch_allowed`) and selection-apply rules as `stream/control/monitor_switch.rs`.
use super::{Failure, Reply, caller, json, read_body, require, require_view_or_launch};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_config::config::Config;
use butterpollo_input_policy::input::KEYBOARD_PERMISSION;
use butterpollo_session::{native::LAUNCH, session::Role, state::Client};
use butterpollo_stream::{
    display_session::Ready,
    state::{Session, Shared},
    stream,
    tls::Connection,
};
use rubylight_native_api::{
    error::ErrorCode,
    monitor_switch::{StreamDisplayInfo, StreamDisplaysResponse, SwitchDisplayRequest},
};
use std::sync::{Arc, PoisonError, Weak, atomic::Ordering};

/// Exact guardrail matching `rust/host/stream/src/stream/control/monitor_switch.rs::monitor_switch_allowed`,
/// checking the caller's live permissions (`client`) so mid-stream keyboard permission grants
/// and revocations take effect immediately.
fn monitor_switch_allowed(s: &Session, client: &Client, config: &Config) -> bool {
    s.launch.role == Role::Stream
        && s.launch.nucleus.is_none()
        && s.launch.guest().is_none()
        && s.monitor_switch_eligible.load(Ordering::Acquire)
        && client.allows(KEYBOARD_PERMISSION)
        && !butterpollo_session::background::enabled(config)
        && !config.get("output_name", "").trim().starts_with("window:")
}

struct EnumeratedDisplay {
    name: String,
    friendly_name: String,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    primary: bool,
}

fn enumerate_displays(h: &Shared) -> Result<Vec<EnumeratedDisplay>, Failure> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(fixture) = h.reconnect_fixture() {
        let raw = fixture
            .monitor_displays
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let ordered = butterpollo_media_policy::monitor_switch::order_active_displays(&raw);
        return Ok(ordered
            .into_iter()
            .enumerate()
            .map(|(i, name)| EnumeratedDisplay {
                friendly_name: format!("Display {}", i + 1),
                name,
                width: 1920,
                height: 1080,
                x: (i as i32) * 1920,
                y: 0,
                primary: i == 0,
            })
            .collect());
    }

    #[cfg(not(any(test, feature = "test-support")))]
    let _ = h;

    let raw = butterpollo_win_io::input::on_input_desktop(
        butterpollo_win_graphics::capture::displays,
    )
    .map_err(|error| {
        tracing::warn!(%error, "native API monitor switch: cannot enumerate active displays");
        Failure::new(
            ErrorCode::TemporarilyUnavailable,
            "Active displays could not be read right now.",
        )
    })?;
    let names: Vec<&str> = raw.iter().map(|d| d.display_name.as_str()).collect();
    let ordered = butterpollo_media_policy::monitor_switch::order_active_displays(&names);
    Ok(ordered
        .into_iter()
        .filter_map(|name| {
            raw.iter()
                .find(|d| d.display_name.eq_ignore_ascii_case(&name))
                .map(|d| EnumeratedDisplay {
                    name,
                    friendly_name: d.friendly_name.clone(),
                    width: d.width,
                    height: d.height,
                    x: d.x,
                    y: d.y,
                    primary: d.primary,
                })
        })
        .collect())
}

fn own_stream(h: &Shared, client: &Client) -> (bool, Option<Arc<Session>>) {
    let sessions = h.sessions.lock().unwrap_or_else(PoisonError::into_inner);
    let mut any_live = false;
    let mut own: Vec<Arc<Session>> = Vec::new();
    for s in sessions.active.values().filter(|s| !s.stopping()) {
        any_live = true;
        if s.launch.client.uuid == client.uuid {
            own.push(s.clone());
        }
    }
    own.sort_by_key(|s| s.launch.role != Role::Stream);
    (any_live, own.into_iter().next())
}

fn monitor_target(h: &Shared, launch_id: &str) -> Option<Arc<Ready>> {
    let mut targets = h
        .monitor_targets
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    targets.retain(|_, target| target.strong_count() > 0);
    targets.get(launch_id).and_then(Weak::upgrade)
}

fn apply_selection(
    h: &Shared,
    s: &Arc<Session>,
    prepared: Option<&Ready>,
    selected: &str,
) -> Result<(), Failure> {
    if s.stopping() {
        return Err(Failure::new(
            ErrorCode::NoSession,
            "The stream ended before the monitor could be switched.",
        ));
    }
    if let Some(prepared) = prepared {
        let prepared_display = prepared.prepared_display_target().0;
        let overridden = butterpollo_media_policy::monitor_switch::override_for_selection(
            selected,
            &prepared_display,
        )
        .is_some();
        let Some((_output, changed)) = prepared.apply_monitor_switch(h, s, selected) else {
            if s.stopping() {
                return Err(Failure::new(
                    ErrorCode::NoSession,
                    "The stream ended before the monitor could be switched.",
                ));
            }
            tracing::debug!(
                client = %s.launch.client.name,
                selected = %selected,
                "native API monitor switch: ignoring switch after owner stream disconnected or changed"
            );
            return Err(Failure::new(
                ErrorCode::SessionBusy,
                "The stream's display ownership changed. Try switching again.",
            ));
        };
        tracing::info!(
            client = %s.launch.client.name,
            selected = %selected,
            prepared = %prepared_display,
            overridden,
            changed,
            "switched stream monitor via native API"
        );
        Ok(())
    } else {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = h.reconnect_fixture() {
            fixture
                .monitor_switches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(selected.to_owned());
            if s.stopping() {
                return Err(Failure::new(
                    ErrorCode::NoSession,
                    "The stream ended before the monitor could be switched.",
                ));
            }
            Ready::publish_monitor_switch_outputs(h, s, selected, selected);
            Ok(())
        } else {
            Err(Failure::new(
                ErrorCode::TemporarilyUnavailable,
                "The stream's display target is not ready to switch yet.",
            ))
        }
        #[cfg(not(any(test, feature = "test-support")))]
        Err(Failure::new(
            ErrorCode::TemporarilyUnavailable,
            "The stream's display target is not ready to switch yet.",
        ))
    }
}

fn build_response(
    h: &Shared,
    client: &Client,
    own: Option<&Arc<Session>>,
    displays: Vec<EnumeratedDisplay>,
) -> StreamDisplaysResponse {
    let eligible = client.allows(LAUNCH)
        && client.allows(KEYBOARD_PERMISSION)
        && own.is_some_and(|s| {
            stream::effective_config(h, &s.launch)
                .is_ok_and(|config| monitor_switch_allowed(s, client, &config))
        });
    let current_display = own
        .map(|s| {
            s.output
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
        .filter(|name| !name.is_empty());
    let prepared_display = own.and_then(|s| {
        monitor_target(h, &s.launch.id)
            .map(|ready| ready.prepared_display_target().0)
            .filter(|name| !name.is_empty())
            .or_else(|| current_display.clone())
    });
    let displays = displays
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let current = current_display
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(&d.name));
            StreamDisplayInfo {
                index: u8::try_from(i + 1).unwrap_or(u8::MAX),
                name: d.name,
                friendly_name: d.friendly_name,
                width: d.width,
                height: d.height,
                x: d.x,
                y: d.y,
                primary: d.primary,
                current,
            }
        })
        .collect();
    StreamDisplaysResponse {
        eligible,
        current_display,
        prepared_display,
        displays,
    }
}

/// `GET /session/displays`.
pub async fn list(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Reply {
    let client = caller(&h, &c)?;
    require_view_or_launch(&client)?;
    let response = tokio::task::spawn_blocking(move || {
        let (_, own) = own_stream(&h, &client);
        let displays = enumerate_displays(&h)?;
        Ok::<_, Failure>(build_response(&h, &client, own.as_ref(), displays))
    })
    .await
    .map_err(|error| Failure::internal("list active displays", error))??;
    Ok(json(StatusCode::OK, &response))
}

/// `POST /session/displays/switch` with `{"name": "\\\\.\\DISPLAY2"}`.
pub async fn switch(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    let client = caller(&h, &c)?;
    require(&client, LAUNCH, "Launch applications")?;
    let bytes = read_body(request).await?;
    let req: SwitchDisplayRequest = serde_json::from_slice(&bytes).map_err(|error| {
        Failure::new(
            ErrorCode::InvalidRequest,
            format!("The body is not a monitor switch request: {error}."),
        )
    })?;
    let requested_name = req.name.trim().to_owned();
    if requested_name.is_empty() {
        return Err(Failure::new(
            ErrorCode::InvalidRequest,
            "name must name an active display.",
        )
        .into());
    }
    let response = tokio::task::spawn_blocking(move || {
        // Re-check live caller permissions after reading the body so revocation applies immediately.
        let client = caller(&h, &c)?;
        require(&client, LAUNCH, "Launch applications")?;
        let (any_live, own) = own_stream(&h, &client);
        if !any_live {
            return Err(Failure::new(
                ErrorCode::NoSession,
                "Nothing is streaming right now.",
            ));
        }
        let s = own.ok_or_else(|| {
            Failure::new(
                ErrorCode::NotSessionOwner,
                "Only the device streaming this session can switch its monitor.",
            )
        })?;
        if s.launch.guest().is_some() {
            return Err(Failure::new(
                ErrorCode::NotSessionOwner,
                "Guest streams follow the host player's display and cannot switch monitors.",
            ));
        }
        if !client.allows(KEYBOARD_PERMISSION) {
            return Err(Failure::new(
                ErrorCode::PermissionRequired,
                "Turn on Keyboard input for this device in the Rubylight console.",
            ));
        }
        let config = stream::effective_config(&h, &s.launch)
            .map_err(|error| Failure::internal("read the stream's configuration", error))?;
        if !monitor_switch_allowed(&s, &client, &config) {
            return Err(Failure::new(
                ErrorCode::NotWritable,
                "This stream cannot switch monitors right now.",
            ));
        }
        let displays = enumerate_displays(&h)?;
        let selected = displays
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(&requested_name))
            .map(|d| d.name.clone())
            .ok_or_else(|| {
                Failure::new(
                    ErrorCode::NotFound,
                    "There is no active display with that name on this host.",
                )
            })?;
        let prepared = monitor_target(&h, &s.launch.id);
        apply_selection(&h, &s, prepared.as_deref(), &selected)?;
        Ok(build_response(&h, &client, Some(&s), displays))
    })
    .await
    .map_err(|error| Failure::internal("switch the stream's monitor", error))??;
    Ok(json(StatusCode::OK, &response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::header;
    use butterpollo_session::native::VIEW;
    use butterpollo_stream::{
        display_session::MonitorOverride, state::test_support::Fixture,
        stream::reconnect_harness::Fixture as ReconnectFixture,
    };

    fn switch_request(name: &str) -> Request {
        let body = serde_json::to_vec(&SwitchDisplayRequest {
            name: name.to_owned(),
        })
        .unwrap();
        Request::builder()
            .method("POST")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn mid_stream_keyboard_permission_grant_enables_listing_and_switching() {
        let f = Fixture::new();
        let reconnect = Arc::new(ReconnectFixture::default());
        *reconnect.monitor_displays.lock().unwrap() =
            vec![r"\\.\DISPLAY1".into(), r"\\.\DISPLAY2".into()];
        f.host.set_reconnect_fixture(reconnect);

        let h = &f.host;
        // Launch stream without KEYBOARD_PERMISSION; `s.launch.client` keeps this launch snapshot.
        let client = f.client(VIEW | LAUNCH);
        assert!(!client.allows(KEYBOARD_PERMISSION));
        let conn = f.connection(true);
        let session = f.session(client, Role::Stream);
        session
            .monitor_switch_eligible
            .store(true, Ordering::Release);
        *session.output.write().unwrap() = r"\\.\DISPLAY1".into();

        let shared = Arc::new(MonitorOverride::default());
        let prep = butterpollo_stream::display_session::test_support::active_output(
            h,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let ready = prep.display.clone();
        let owner_gen = ready.bind_monitor_override(shared, true).unwrap();
        session
            .monitor_switch_generation
            .store(owner_gen, Ordering::Release);
        h.monitor_targets
            .lock()
            .unwrap()
            .insert(session.launch.id.clone(), Arc::downgrade(&ready));

        // Before grant: GET reports ineligible and POST refuses with PermissionRequired.
        let before = list(State(h.clone()), Extension(conn.clone()))
            .await
            .expect("list succeeds before grant");
        let before_body: StreamDisplaysResponse =
            serde_json::from_slice(&to_bytes(before.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(!before_body.eligible);

        let err = switch(
            State(h.clone()),
            Extension(conn.clone()),
            switch_request(r"\\.\DISPLAY2"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0.code, ErrorCode::PermissionRequired);

        // Grant Keyboard input permission live in `h.paired` while `session.launch.client` stays stale.
        {
            let mut paired = h.paired.write().unwrap();
            paired.clients[0].perm |= KEYBOARD_PERMISSION;
        }
        assert!(!session.launch.client.allows(KEYBOARD_PERMISSION));

        // After mid-stream grant: GET reports eligible and POST switches cleanly.
        let after = list(State(h.clone()), Extension(conn.clone()))
            .await
            .expect("list succeeds after grant");
        let after_body: StreamDisplaysResponse =
            serde_json::from_slice(&to_bytes(after.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(after_body.eligible);

        let switched = switch(
            State(h.clone()),
            Extension(conn),
            switch_request(r"\\.\DISPLAY2"),
        )
        .await
        .expect("switch succeeds after mid-stream keyboard permission grant");
        assert_eq!(switched.status(), StatusCode::OK);
        let switched_body: StreamDisplaysResponse =
            serde_json::from_slice(&to_bytes(switched.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(switched_body.eligible);
        assert_eq!(
            switched_body.current_display.as_deref(),
            Some(r"\\.\DISPLAY2")
        );
        assert_eq!(ready.output(), r"\\.\DISPLAY2");
        assert_eq!(*session.output.read().unwrap(), r"\\.\DISPLAY2");
    }

    #[tokio::test]
    async fn concurrent_native_switches_keep_override_owner_and_follower_aligned() {
        let f = Fixture::new();
        let reconnect = Arc::new(ReconnectFixture::default());
        *reconnect.monitor_displays.lock().unwrap() = vec![
            r"\\.\DISPLAY1".into(),
            r"\\.\DISPLAY2".into(),
            r"\\.\DISPLAY3".into(),
        ];
        f.host.set_reconnect_fixture(reconnect);

        let h = &f.host;
        let owner_client = f.client(u32::MAX);
        let mut guest_client = owner_client.clone();
        guest_client.uuid = "guest-device".into();
        let conn = f.connection(true);
        let owner = f.session(owner_client, Role::Stream);
        owner.monitor_switch_eligible.store(true, Ordering::Release);
        *owner.output.write().unwrap() = r"\\.\DISPLAY1".into();

        let mut guest_launch = f.launch(guest_client, Role::Stream);
        guest_launch.options.insert(
            butterpollo_session::multiclient::LAUNCH_OPTION.into(),
            "1".into(),
        );
        let guest = Session::new(guest_launch.clone(), Default::default());
        *guest.output.write().unwrap() = r"\\.\DISPLAY1".into();
        h.sessions
            .lock()
            .unwrap()
            .active
            .insert(guest_launch.id.clone(), guest.clone());

        let shared = Arc::new(MonitorOverride::default());
        let prep = butterpollo_stream::display_session::test_support::active_output(
            h,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let ready = prep.display.clone();
        let owner_gen = ready.bind_monitor_override(shared, true).unwrap();
        owner
            .monitor_switch_generation
            .store(owner_gen, Ordering::Release);
        h.monitor_targets
            .lock()
            .unwrap()
            .insert(owner.launch.id.clone(), Arc::downgrade(&ready));

        let targets = [r"\\.\DISPLAY1", r"\\.\DISPLAY2", r"\\.\DISPLAY3"];
        let mut tasks = Vec::new();
        for i in 0..18usize {
            let h = h.clone();
            let c = conn.clone();
            let target = targets[i % targets.len()];
            tasks.push(tokio::spawn(async move {
                switch(State(h), Extension(c), switch_request(target)).await
            }));
        }
        for task in tasks {
            let resp = task.await.unwrap().expect("concurrent switch succeeds");
            assert_eq!(resp.status(), StatusCode::OK);
        }

        let live = ready.output();
        assert_eq!(*owner.output.read().unwrap(), live);
        assert_eq!(*guest.output.read().unwrap(), live);
    }
}
