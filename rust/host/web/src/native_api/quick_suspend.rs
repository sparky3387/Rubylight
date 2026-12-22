//! `GET /session/suspend`, `POST /session/suspend` and `POST /session/resume`
//! (`docs/native-api.md`, "Quick Suspend"): the running game's paused state,
//! and pausing or resuming it. Reading needs View or Launch; acting needs
//! Launch or Host control, and the session's ownership unless the device has
//! Host control (`butterpollo_stream::quick_suspend`). A refusal answers 200
//! with `state` `refused`, its stable `reason` and a plain-English `message`,
//! as the control message `0x554B` does.
use super::{
    Failure, Reply, caller, json, read_body, require, require_host_control, require_view_or_launch,
};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_session::{native::LAUNCH, state::Client};
use butterpollo_stream::{
    quick_suspend::{self, Status, Who},
    state::Shared,
    tls::Connection,
};
use rubylight_native_api::{error::ErrorCode, quick_suspend::QuickSuspendRequest};

/// `GET /session/suspend`.
pub async fn read(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Reply {
    let client = caller(&h, &c)?;
    require_view_or_launch(&client)?;
    let status = tokio::task::spawn_blocking(move || quick_suspend::status(&h))
        .await
        .map_err(|error| Failure::internal("run Quick Suspend", error))?;
    Ok(json(StatusCode::OK, &status.native()))
}

/// `POST /session/suspend` with `{}`.
pub async fn suspend(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    acting(&h, &c, request).await?;
    answer(h, c, |h, client| {
        quick_suspend::suspend(h, Who::Device(client))
    })
    .await
}

/// `POST /session/resume` with `{}`.
pub async fn resume(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    acting(&h, &c, request).await?;
    answer(h, c, |h, client| {
        quick_suspend::resume(h, Who::Device(client))
    })
    .await
}

fn require_acting(h: &Shared, c: &Connection) -> Result<Client, Failure> {
    let client = caller(h, c)?;
    require(&client, LAUNCH, "Launch applications").or_else(|_| require_host_control(&client))?;
    Ok(client)
}

/// Validates that the caller has Launch or Host control and reads its empty body.
async fn acting(h: &Shared, c: &Connection, request: Request) -> Result<(), Failure> {
    require_acting(h, c)?;
    let bytes = read_body(request).await?;
    if !bytes.iter().all(u8::is_ascii_whitespace) {
        serde_json::from_slice::<QuickSuspendRequest>(&bytes).map_err(|error| {
            Failure::new(
                ErrorCode::InvalidRequest,
                format!("The body is not a Quick Suspend request: {error}."),
            )
        })?;
    }
    Ok(())
}

/// Runs `work` off the async task after rechecking live pairing and permissions:
/// a suspend lists processes and writes to disk.
async fn answer(
    h: Shared,
    c: Connection,
    work: impl FnOnce(&Shared, &Client) -> Status + Send + 'static,
) -> Reply {
    let status = tokio::task::spawn_blocking(move || -> Result<Status, Failure> {
        let client = require_acting(&h, &c)?;
        Ok(work(&h, &client))
    })
    .await
    .map_err(|error| Failure::internal("run Quick Suspend", error))??;
    Ok(json(StatusCode::OK, &status.native()))
}
