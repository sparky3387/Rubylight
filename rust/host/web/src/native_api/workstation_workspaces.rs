//! Paired Work workspace sync. Only an independently verified controller can
//! read a catalog. There is no fallthrough to a gaming or hub identity.
use super::{Failure, Reply, caller, json, read_body_limit, require};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_session::{native::VIEW, workstation::AccessPath};
use butterpollo_stream::{network, state::Shared, tls::Connection};
use rubylight_native_api::{error::ErrorCode, workstation_workspaces as wire};

const _: () = assert!(super::MAX_BODY == wire::MAX_REQUEST_BYTES);

fn path(c: &Connection) -> AccessPath {
    match network::peer_reach(c.peer) {
        network::Reach::Lan | network::Reach::Pc => AccessPath::Lan,
        network::Reach::Wan => AccessPath::Wan,
    }
}

fn current(
    h: &Shared,
    c: &Connection,
    device: &str,
    access: AccessPath,
) -> Option<butterpollo_session::workstation::access::ControllerAccess> {
    if c.second_screen || path(c) != access {
        return None;
    }
    let client = caller(h, c).ok()?;
    if client.uuid != device || !client.allows(VIEW) {
        return None;
    }
    let paired = h.paired.read().ok()?;
    h.work_access
        .control_evidence(&paired.clients, &client, access)
}

pub(super) fn offered(h: &Shared, c: &Connection) -> bool {
    h.workspaces.get().is_some_and(|endpoint| {
        !c.second_screen
            && caller(h, c).is_ok_and(|client| {
                let access = path(c);
                current(h, c, &client.uuid, access).is_some_and(|grant| endpoint.offered(grant))
            })
    })
}

fn failure(code: ErrorCode) -> Failure {
    let message = match code {
        ErrorCode::PermissionRequired => "An active Work control grant is required.",
        ErrorCode::NotSessionOwner => "This workstation attachment has expired.",
        ErrorCode::RevisionConflict => "The workspaces changed. Refresh before saving.",
        ErrorCode::NotFound => "This workspace is no longer available.",
        ErrorCode::InvalidRequest | ErrorCode::InvalidValue => "Invalid workspace request.",
        ErrorCode::TooLarge => "The workspace storage limit was reached.",
        _ => "Workspace sync is unavailable.",
    };
    Failure::new(code, message)
}

pub(super) async fn write(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    let client = caller(&h, &c)?;
    require(&client, VIEW, "View streams")?;
    if c.second_screen || h.workspaces.get().is_none() {
        return Err(failure(ErrorCode::PermissionRequired).into());
    }
    let bytes = read_body_limit(request, wire::MAX_REQUEST_BYTES).await?;
    let request: wire::Request =
        serde_json::from_slice(&bytes).map_err(|_| failure(ErrorCode::InvalidRequest))?;
    let snapshot = tokio::task::spawn_blocking(move || -> Result<_, Failure> {
        // Re-verify live pairing and View permission after reading the body so
        // revocation mid-body cannot sync workspace changes.
        let live_client = caller(&h, &c)?;
        require(&live_client, VIEW, "View streams")?;
        if c.second_screen {
            return Err(failure(ErrorCode::PermissionRequired));
        }
        let service = h
            .workspaces
            .get()
            .ok_or_else(|| failure(ErrorCode::PermissionRequired))?;
        let access = path(&c);
        service
            .sync(&request, || current(&h, &c, &live_client.uuid, access))
            .map_err(failure)
    })
    .await
    .map_err(|_| failure(ErrorCode::Internal))??;
    Ok(json(StatusCode::OK, &snapshot))
}
