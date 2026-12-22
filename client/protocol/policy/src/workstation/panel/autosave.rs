//! Opt-in, per-attachment layout saving. A timer receives only opaque local
//! revisions. The paired request is built from the current scene at dispatch.

use super::{
    Catalog, Controls, Effect, Entry, Error, Layout, Operation, Scene, State, WorkSession,
    next_version,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AutosaveTicket {
    selection: u64,
    scene: u64,
}

pub(in crate::workstation) struct Selection {
    pub(in crate::workstation) id: u64,
    epoch: u64,
    baseline: Option<Layout>,
}

fn normalized(mut layout: Layout) -> Layout {
    // Surface enumeration order is independent of stacking order.
    layout.windows.sort_by_key(|p| p.app_id);
    layout.displays.sort_by_key(|d| d.id);
    layout
}

fn project(scene: &Scene, entry: &Entry) -> Option<Layout> {
    let apps = &entry.workspace.applications;
    // Do not save an incomplete snapshot over existing placements or
    // conflate two documents opened in the same approved application.
    if apps.iter().any(|app| !scene.applications.contains(app)) {
        return None;
    }
    scene.placements(entry).map(normalized)
}

impl Catalog {
    pub(super) fn select_autosave(&mut self, id: u64, enabled: bool) -> Result<(), Error> {
        let active = self.panel.autosave.as_ref().is_some_and(|s| s.id == id);
        if enabled == active {
            return Err(Error::Stale);
        }
        let selection = if enabled {
            Some(Selection {
                id,
                epoch: next_version(),
                baseline: project(self.panel.scene()?, self.find(id)?),
            })
        } else {
            None
        };
        self.panel.set(State::Ready);
        self.panel.autosave = selection;
        Ok(())
    }

    /// Opening the selected document for the first time isn't a layout edit.
    /// Returning to a layout already on the host needs no write, but *is* a
    /// new baseline if the user opted in with a different arrangement.
    pub(super) fn observe_autosave_baseline(&mut self) {
        let (Some(selection), Some(scene)) = (&self.panel.autosave, &self.panel.scene) else {
            return;
        };
        let Ok(entry) = self.find(selection.id) else {
            return;
        };
        if let Some(candidate) = project(scene, entry)
            && (selection.baseline.is_none()
                || entry.layout.clone().map(normalized).as_ref() == Some(&candidate))
            && let Some(selected) = &mut self.panel.autosave
        {
            selected.baseline = Some(candidate);
        }
    }

    pub(in crate::workstation) fn check_autosave(
        &self,
        ticket: AutosaveTicket,
    ) -> Result<(), Error> {
        if self.panel.scene_floor != ticket.scene
            || self.panel.scene.is_none()
            || !self
                .panel
                .autosave
                .as_ref()
                .is_some_and(|s| s.epoch == ticket.selection)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Keep a selection through a successful response only if it still
    /// describes the same approved apps. An external layout edit or a refresh
    /// that filtered the entry requires fresh consent before another write.
    pub(in crate::workstation) fn reconcile_autosave(
        &mut self,
        selection: Option<Selection>,
        previous: Option<&Entry>,
        operation: &Operation,
    ) {
        let (Some(mut selected), Some(old)) = (selection, previous) else {
            return;
        };
        let Ok(current) = self.find(selected.id) else {
            return;
        };
        if old.workspace.applications != current.workspace.applications {
            return;
        }
        if matches!(operation, Operation::Save { id: Some(id), layout: Some(_), .. } if *id == selected.id)
        {
            selected.baseline = current.layout.clone().map(normalized);
        } else if old.layout != current.layout {
            return;
        }
        self.panel.autosave = Some(selected);
    }
}

impl WorkSession {
    /// Called after a scene update or acknowledged operation. An edit in
    /// flight is serialized by the catalog. Completion will check again.
    pub fn workspace_autosave_ticket(&self) -> Option<AutosaveTicket> {
        self.check_presented_owner(self.presented?).ok()?;
        let catalog = self.catalog.as_ref()?;
        let panel = &catalog.panel;
        if panel.state != State::Ready || panel.confirmed.is_some() {
            return None;
        }
        let selection = panel.autosave.as_ref()?;
        let entry = catalog.find(selection.id).ok()?;
        let candidate = project(panel.scene.as_ref()?, entry)?;
        if selection.baseline.as_ref() == Some(&candidate)
            || entry.layout.clone().map(normalized).as_ref() == Some(&candidate)
        {
            return None;
        }
        Some(AutosaveTicket {
            selection: selection.epoch,
            scene: panel.scene_floor,
        })
    }

    pub fn begin_workspace_autosave(&mut self, ticket: AutosaveTicket) -> Result<Effect, Error> {
        if self.workspace_autosave_ticket() != Some(ticket) {
            return Err(Error::Stale);
        }
        let catalog = self.panel_catalog()?;
        let id = catalog.panel.autosave.as_ref().ok_or(Error::Stale)?.id;
        let layout = project(catalog.panel.scene()?, catalog.find(id)?).ok_or(Error::Stale)?;
        let request = match catalog.autosave(id, layout) {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(Effect::Unchanged),
            Err(error) => {
                catalog.panel.failed();
                return Err(error);
            }
        };
        let mut effect = catalog.panel.send(request);
        if let Effect::Send(attempt) = &mut effect {
            attempt.automatic = Some(ticket);
        }
        Ok(effect)
    }
}

impl Controls<'_> {
    /// Only for a locally superseded scene before the transport starts a
    /// write. Keep the consumed request ID and the acknowledged revision.
    pub fn discard_unsent_autosave(&mut self, attempt: &super::Attempt) -> Result<(), Error> {
        let ticket = attempt.automatic.ok_or(Error::Invalid)?;
        self.0.check_attempt(attempt)?;
        self.0.workspaces()?.discard_superseded_autosave(ticket)
    }

    /// Scheduling failed locally before reserving any host request.
    pub fn autosave_unavailable(&mut self) {
        if let Some(catalog) = &mut self.0.catalog
            && catalog.panel.autosave.is_some()
            && catalog.panel.state == State::Ready
        {
            catalog.panel.failed();
        }
    }

    pub fn begin_autosave(&mut self, ticket: AutosaveTicket) -> Result<Effect, Error> {
        self.0.begin_workspace_autosave(ticket)
    }
}
