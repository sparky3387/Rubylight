//! Host-only operations on a verified saved workspace. Launch is distinct
//! from viewing, reconnecting and the paired catalog sync protocol.

use super::{
    Application, ControllerAccess, Endpoint, ErrorCode, Permit, Restore, RestoreMode, RestoreScene,
    WindowHost,
};
use crate::workstation::{
    child::{ChildProvider, ChildWorker},
    presentation::{
        bridge::{AccessUnit, ApprovalScope},
        feed::{Feed, WindowSource},
    },
    provider::Coordinator,
    supervisor::{LaunchReply, LaunchRequest, SupervisedDesktop, VideoLauncher},
};
use std::{collections::BTreeSet, sync::MutexGuard};

/// Starting a process does not assert that a window exists, that the app
/// opened a document or that the stream is ready. Never retry a lost
/// acknowledgement automatically. Inspect the worker before a new action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    Started,
    CheckRequired,
}

fn validate_running(running: &[u64]) -> Result<(), ErrorCode> {
    if running.len() > rubylight_native_api::workspace::MAX_APPLICATIONS
        || running.contains(&0)
        || running.iter().collect::<BTreeSet<_>>().len() != running.len()
    {
        return Err(ErrorCode::InvalidValue);
    }
    Ok(())
}

type Live<'a, L, W> = MutexGuard<'a, Coordinator<ChildProvider<SupervisedDesktop<L>, W>>>;

// A different coordinator or raw admission cannot satisfy this paired
// start, even with the same device UUID. Always acquire the catalog first.
fn active_controller<'a, L: VideoLauncher, W: ChildWorker>(
    host: &'a WindowHost<L, W>,
    permit: &Permit,
) -> Result<Live<'a, L, W>, ErrorCode> {
    let mut live = host.lock().map_err(|_| ErrorCode::Internal)?;
    let owner = &permit.attachment;
    let started = live
        .workspace_permit(&owner.device, owner.path, &permit.approved)
        .ok_or(ErrorCode::PermissionRequired)?;
    // Pairing a different device changes the layout-pruning roster
    // without replacing this controller's grant or application.
    if started.attachment != *owner
        || started.worker != permit.worker
        || !started
            .access
            .as_ref()
            .zip(permit.access.as_ref())
            .is_some_and(|(start, now)| start.same_grant(now))
    {
        return Err(ErrorCode::PermissionRequired);
    }
    Ok(live)
}

impl Endpoint {
    /// Open a saved application that is already running. A placement is not
    /// proof of membership or liveness. Use the exact reference on disk, even
    /// on a device with no saved layout. Never reopen an absent application.
    ///
    /// Release both the journal and coordinator between phases. No catalog
    /// lock spans a worker selection, WGC open or caller's use of the feed.
    pub fn open_running_window<L: VideoLauncher, W: ChildWorker>(
        &self,
        host: &WindowHost<L, W>,
        proposal: &Restore,
        scene: RestoreScene<'_>,
        application_id: u64,
        authorize: &dyn Fn() -> Option<ControllerAccess>,
    ) -> Result<Feed<impl WindowSource<Encoded = AccessUnit> + use<L, W>>, ErrorCode> {
        let approvals = self
            .approvals
            .clone()
            .ok_or(ErrorCode::PermissionRequired)?;
        validate_running(scene.running)?;
        if !scene.running.contains(&application_id) {
            return Err(ErrorCode::NotFound);
        }
        let check = || -> Result<(Permit, Application), ErrorCode> {
            let (permit, entry) = self
                .store
                .checked_entry(proposal, scene, || self.authorized(authorize()?))?;
            let application = entry
                .workspace
                .applications
                .into_iter()
                .find(|app| app.id == application_id)
                .ok_or(ErrorCode::NotFound)?;
            Ok((permit, application))
        };
        let expected = check()?;
        let (permit, application) = &expected;
        let current = || active_controller(host, permit);
        let selection = current()?
            .select_running_window(&permit.attachment, *application)
            .map_err(|_| ErrorCode::TemporarilyUnavailable)?;
        if check()? != expected {
            return Err(ErrorCode::PermissionRequired);
        }
        let mut feed = current()?
            .open_window(&permit.attachment, selection)
            .map_err(|_| ErrorCode::TemporarilyUnavailable)?;
        if check()? != expected {
            return Err(ErrorCode::PermissionRequired);
        }
        let target = *application;
        feed.bind_saved_application(target, move || {
            approvals().is_some_and(|apps| super::allows(&apps, &target))
        })
        .map_err(|_| ErrorCode::PermissionRequired)?;
        Ok(feed)
    }

    /// Explicit restore only. Recompute the saved entry before creating a
    /// suspended instance and again at the point where it may first run.
    /// No monitor placement, app command, argument or path comes from a client.
    pub fn launch_missing_application<L: VideoLauncher, W: ChildWorker>(
        &self,
        host: &WindowHost<L, W>,
        proposal: &Restore,
        scene: RestoreScene<'_>,
        application_id: u64,
        authorize: &dyn Fn() -> Option<ControllerAccess>,
    ) -> Result<LaunchOutcome, ErrorCode> {
        let approvals = self
            .approvals
            .as_ref()
            .ok_or(ErrorCode::PermissionRequired)?;
        if scene.mode != RestoreMode::Explicit {
            return Err(ErrorCode::PermissionRequired);
        }
        validate_running(scene.running)?;
        if scene.running.contains(&application_id) {
            return Err(ErrorCode::HostInUse);
        }
        let refresh = || self.authorized(authorize()?);
        let (permit, entry) = self.store.checked_entry(proposal, scene, refresh)?;
        let app = entry
            .workspace
            .applications
            .iter()
            .find(|app| app.id == application_id && proposal.reopen.contains(app))
            .ok_or(ErrorCode::NotFound)?;
        // A document requires an app-specific, verified reopen adapter. Do
        // not substitute a blank application for the requested document.
        if app.reopen.is_some() {
            return Err(ErrorCode::InvalidValue);
        }
        let owner = &permit.attachment;
        let scope = ApprovalScope::new(owner.id, owner.presentation);
        // The worker and desktop checks can take time. Re-read only the
        // independent approval snapshot and grant lifetime at dispatch.
        // The ordinary authorize callback also acquires the coordinator.
        let still_allowed = || {
            approvals().is_some_and(|apps| super::allows(&apps, app))
                && permit
                    .access
                    .as_ref()
                    .is_some_and(ControllerAccess::current)
        };
        let prepared = active_controller(host, &permit)?
            .application_launch(
                owner,
                LaunchRequest::Prepare {
                    application_id,
                    scope,
                },
                still_allowed,
            )
            .map_err(|_| ErrorCode::TemporarilyUnavailable)?;
        let LaunchReply::Prepared { ticket } = prepared else {
            return Err(ErrorCode::TemporarilyUnavailable);
        };
        // Hold the catalog writer only across the final authorization and
        // commit. A racing edit must win before this point or wait until after.
        let result = self
            .store
            .with_checked_entry(proposal, scene, refresh, |current, fresh| {
                if current != permit || fresh != entry {
                    return Err(ErrorCode::PermissionRequired);
                }
                let mut live = active_controller(host, &permit)?;
                match live.application_launch(owner, LaunchRequest::Start { ticket }, still_allowed)
                {
                    Ok(LaunchReply::Started { .. }) => Ok(LaunchOutcome::Started),
                    Ok(LaunchReply::Cancelled { .. }) => Err(ErrorCode::PermissionRequired),
                    // A worker can lose its final proof after resumption.
                    // Require inspection, even on an explicit refusal here.
                    _ => Ok(LaunchOutcome::CheckRequired),
                }
            });
        if result.is_err() {
            // Cancellation never starts a process or terminates a running one.
            // If ownership changed, the worker's independent deadline expires it.
            if let Ok(mut live) = host.lock() {
                let _ = live.application_launch(owner, LaunchRequest::Cancel { ticket }, || true);
            }
        }
        result
    }
}
