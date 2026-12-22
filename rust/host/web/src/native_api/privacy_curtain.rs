//! `GET` and `POST /session/privacy-curtain`: read and live-toggle the host's physical
//! monitor privacy curtain (`off` / `blank` / `poster`).
use super::{Failure, Reply, caller, json, read_body, require, require_view_or_launch};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_config::config::PrivacyCurtainMode as HostMode;
use butterpollo_session::{
    native::{LAUNCH, host_control},
    state::Client,
};
use butterpollo_stream::{privacy_curtain::CurtainSnapshot, state::Shared, tls::Connection};
use rubylight_native_api::{
    error::ErrorCode,
    privacy_curtain::{
        PrivacyCurtainMode as WireMode, PrivacyCurtainStatus, PrivacyCurtainToggleRequest,
    },
};

fn to_wire_mode(mode: HostMode) -> WireMode {
    match mode {
        HostMode::Off => WireMode::Off,
        HostMode::Blank => WireMode::Blank,
        HostMode::Poster => WireMode::Poster,
    }
}

fn to_wire_status(snap: CurtainSnapshot) -> PrivacyCurtainStatus {
    PrivacyCurtainStatus {
        mode: to_wire_mode(snap.mode),
        active: snap.active,
        emergency_dismissed: snap.emergency_dismissed,
        can_toggle: snap.can_toggle,
        monitors_covered: snap.monitors_covered,
    }
}

/// The second screen belongs to the same paired device as the first.
fn require_toggle(h: &Shared, client: &Client) -> Result<(), Failure> {
    require(client, LAUNCH, "Launch applications")?;
    if host_control(client)
        || h.session_snapshot().owner.as_deref().is_some_and(|owner| {
            butterpollo_session::state::device_uuid(owner)
                == butterpollo_session::state::device_uuid(&client.uuid)
        })
    {
        return Ok(());
    }
    Err(Failure::new(
        ErrorCode::NotSessionOwner,
        "Only the device playing the game, or a device with Host control, can toggle the privacy curtain.",
    ))
}

/// `GET /session/privacy-curtain`.
pub async fn read(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Reply {
    let client = caller(&h, &c)?;
    require_view_or_launch(&client)?;
    let can_toggle = require_toggle(&h, &client).is_ok();
    let snap = h.privacy_curtain.snapshot(can_toggle);
    Ok(json(StatusCode::OK, &to_wire_status(snap)))
}

/// `POST /session/privacy-curtain` with `{"mode": "off" | "blank" | "poster"}`.
pub async fn toggle(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    let client = caller(&h, &c)?;
    require(&client, LAUNCH, "Launch applications")?;
    let bytes = read_body(request).await?;
    let req: PrivacyCurtainToggleRequest = serde_json::from_slice(&bytes).map_err(|error| {
        Failure::new(
            ErrorCode::InvalidRequest,
            format!("The body is not a privacy curtain request: {error}."),
        )
    })?;
    let mode = match req.mode {
        WireMode::Off => HostMode::Off,
        WireMode::Blank => HostMode::Blank,
        WireMode::Poster => HostMode::Poster,
        WireMode::Unknown => {
            return Err(Failure::new(
                ErrorCode::InvalidRequest,
                "mode must be off, blank, or poster.",
            )
            .into());
        }
    };
    // Only the device playing the game, or a device with Host control, may move the
    // physical monitors' curtain; rechecked here together with pairing and Launch,
    // right before it runs, so a body that trickled in while permissions or ownership
    // changed cannot act on the arrival snapshot.
    let toggled = tokio::task::spawn_blocking(move || -> Result<CurtainSnapshot, Failure> {
        let client = caller(&h, &c)?;
        require_toggle(&h, &client)?;
        Ok(h.privacy_curtain.set_mode(mode, &h.directory))
    })
    .await
    .map_err(|_| {
        Failure::new(
            ErrorCode::Internal,
            "Privacy curtain toggle task terminated unexpectedly.",
        )
    })??;
    Ok(json(StatusCode::OK, &to_wire_status(toggled)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::header};
    use butterpollo_stream::state::test_support::Fixture;
    use tokio::io::AsyncWriteExt;
    use tokio_util::io::ReaderStream;

    #[tokio::test]
    async fn view_and_host_control_without_launch_cannot_toggle() {
        let f = Fixture::new();
        f.client(butterpollo_session::native::VIEW);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        let _stream = f.host.privacy_curtain.begin_stream(
            "test".into(),
            &f.host.config.read().unwrap(),
            None,
            &f.host.directory,
        );
        assert!(f.host.privacy_curtain.snapshot(true).can_toggle);
        let response = read(State(f.host.clone()), Extension(f.connection(true)))
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let status: PrivacyCurtainStatus = serde_json::from_slice(&body).unwrap();
        assert!(!status.can_toggle);
    }

    #[tokio::test]
    async fn toggle_rechecks_live_permissions_after_body_arrives() {
        // Case 1: LAUNCH revoked while the body streams in.
        let f = Fixture::new();
        let _ = f.client(butterpollo_session::native::VIEW | LAUNCH);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        let conn = f.connection(true);
        let (reader, mut writer) = tokio::io::duplex(256);
        let req = Request::builder()
            .method("POST")
            .uri("/api/native/v1/session/privacy-curtain")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReaderStream::new(reader)))
            .unwrap();
        let h = f.host.clone();
        let task = tokio::spawn(async move { toggle(State(h), Extension(conn), req).await });
        writer.write_all(br#"{"mode":"#).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        f.host.paired.write().unwrap().clients[0].perm = butterpollo_session::native::VIEW;
        writer.write_all(br#""blank"}"#).await.unwrap();
        drop(writer);
        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err.0.code, ErrorCode::PermissionRequired);
        assert_eq!(f.host.privacy_curtain.snapshot(true).mode, HostMode::Off);

        // Case 2: host_control revoked while the body streams in (no active session owned).
        let f = Fixture::new();
        let _ = f.client(LAUNCH);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        let conn = f.connection(true);
        let (reader, mut writer) = tokio::io::duplex(256);
        let req = Request::builder()
            .method("POST")
            .uri("/api/native/v1/session/privacy-curtain")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReaderStream::new(reader)))
            .unwrap();
        let h = f.host.clone();
        let task = tokio::spawn(async move { toggle(State(h), Extension(conn), req).await });
        writer.write_all(br#"{"mode":"#).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        f.host.paired.write().unwrap().clients[0]
            .extra
            .remove("host_control");
        writer.write_all(br#""blank"}"#).await.unwrap();
        drop(writer);
        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err.0.code, ErrorCode::NotSessionOwner);
        assert_eq!(f.host.privacy_curtain.snapshot(true).mode, HostMode::Off);
    }
}
