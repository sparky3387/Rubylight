//! Paired Work routes. The runtime re-resolves the exact grant and member
//! before executing. A catalog, game grant or second screen is insufficient.
use super::{Failure, Reply, caller, json, read_body_limit, require};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_session::native::VIEW;
use butterpollo_stream::{
    state::Shared,
    tls::Connection,
    workstation::runtime::{Request as Operation, access_path},
};
use rubylight_native_api::{error::ErrorCode, workstation as wire};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const _: () = assert!(super::MAX_BODY == wire::MAX_REQUEST_BYTES);

pub(super) fn offered(h: &Shared, c: &Connection) -> bool {
    if h.work_runtime.get().is_none() || c.second_screen {
        return false;
    }
    let Ok(client) = caller(h, c) else {
        return false;
    };
    let Ok(paired) = h.paired.read() else {
        return false;
    };
    h.work_access
        .viewer_evidence(&paired.clients, &client, access_path(c.peer))
        .is_some()
}
fn failure(code: ErrorCode) -> Failure {
    let message = match code {
        ErrorCode::PermissionRequired => "An active Work grant is required.",
        ErrorCode::NotSessionOwner => "This workstation attachment has expired.",
        ErrorCode::RevisionConflict => "The workstation changed. Refresh before acting.",
        ErrorCode::NoSession => "No workstation is running on this PC.",
        ErrorCode::InvalidRequest | ErrorCode::InvalidValue => "Invalid workstation request.",
        ErrorCode::SessionBusy => "A workstation request is already in progress.",
        ErrorCode::TemporarilyUnavailable => "This workstation operation is unavailable.",
        _ => "Workstation control is unavailable.",
    };
    Failure::new(code, message)
}

async fn gate(h: &Shared, c: &Connection) -> Result<(), Failure> {
    let client = caller(h, c)?;
    require(&client, VIEW, "View streams")?;
    if c.second_screen || h.work_runtime.get().is_none() {
        return Err(failure(ErrorCode::PermissionRequired));
    }
    let (h, c) = (h.clone(), c.clone());
    if !tokio::task::spawn_blocking(move || offered(&h, &c))
        .await
        .unwrap_or(false)
    {
        return Err(failure(ErrorCode::PermissionRequired));
    }
    Ok(())
}

struct Cancellation(Arc<AtomicBool>);
impl Drop for Cancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release)
    }
}
async fn dispatch(h: Shared, c: Connection, r: Operation) -> Reply {
    if let Operation::Displays(wire::DisplaysRequest {
        operation: wire::DisplaysOperation::Apply { displays, .. },
        ..
    }) = &r
        && displays.len() > 1
    {
        return Err(Failure::new(ErrorCode::InvalidValue, "This Windows child session supports one display. Select one display to apply resolution, scale and orientation.").into());
    }
    let cancel = Cancellation(Arc::default());
    let flag = cancel.0.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<_, Failure> {
        // Recheck live pairing and View permission right before executing.
        let client = caller(&h, &c)?;
        require(&client, VIEW, "View streams")?;
        if c.second_screen {
            return Err(failure(ErrorCode::PermissionRequired));
        }
        let runtime = h
            .work_runtime
            .get()
            .ok_or_else(|| failure(ErrorCode::PermissionRequired))?;
        runtime
            .request(&h, &client, access_path(c.peer), r, &flag)
            .map_err(failure)
    })
    .await
    .map_err(|_| failure(ErrorCode::Internal))??;
    Ok(json(StatusCode::OK, &result))
}
pub(super) async fn status(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Reply {
    gate(&h, &c).await?;
    dispatch(h, c, Operation::Status).await
}
macro_rules! route {
    ($name:ident,$op:ident) => {
        pub(super) async fn $name(
            State(h): State<Shared>,
            Extension(c): Extension<Connection>,
            request: Request,
        ) -> Reply {
            gate(&h, &c).await?;
            let bytes = read_body_limit(request, wire::MAX_REQUEST_BYTES).await?;
            let op = Operation::$op(
                serde_json::from_slice(&bytes).map_err(|_| failure(ErrorCode::InvalidRequest))?,
            );
            dispatch(h, c, op).await
        }
    };
}
route!(session, Session);
route!(viewers, Viewers);
route!(displays, Displays);
route!(apps, Apps);
route!(manage, Manage);
route!(browser, Browser);
route!(files, Files);
