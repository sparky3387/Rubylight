//! Work controller workspace sync. One in-flight operation at a time. Dropping
//! the attachment also drops the private catalog, pending mutation and token.

use super::{FrameStamp, WorkSession, panel::Panel};
use crate::http::{Feature, HostCapabilities};
use rubylight_native_api::{
    error::ErrorCode,
    workspace::{Display, Layout, Workspace},
    workstation_workspaces::{
        Entry, MAX_REQUEST_BYTES, MAX_WORKSPACES, Operation, Request, Response,
    },
};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Pending,
    RefreshRequired,
    Invalid,
    Stale,
    TooLarge,
    Missing,
}

pub struct Catalog {
    attachment: String,
    generation: u64,
    next: u64,
    revision_floor: u64,
    pending: Option<Request>,
    current: Option<Response>,
    pub(super) panel: Panel,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("generation", &self.generation)
            .field("pending", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}

pub use rubylight_native_api::workstation_workspaces::{Restore, RestoreMode};

impl WorkSession {
    /// Feed the capability result and the exact stamp from the authenticated
    /// control attachment. A delayed response must not retire a newer owner.
    pub fn bind_workspaces(
        &mut self,
        caps: &HostCapabilities,
        stamp: FrameStamp,
        attachment: &str,
    ) -> Result<(), Error> {
        if !self
            .media_scope(stamp)
            .is_ok_and(|scope| scope.owns_input())
        {
            return Err(Error::Stale);
        }
        if self.catalog_retired || !caps.has(Feature::WorkstationWorkspaces) {
            // A cached capability must never restart request IDs for this attachment.
            self.catalog_retired |= self.catalog.take().is_some();
            return Err(Error::Unavailable);
        }
        if attachment.is_empty()
            || attachment.len() > 128
            || !attachment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Invalid);
        }
        if let Some(current) = &self.catalog {
            return if current.attachment == attachment {
                Ok(())
            } else {
                Err(Error::Stale)
            };
        }
        self.catalog = Some(Catalog {
            attachment: attachment.to_owned(),
            generation: stamp.generation,
            next: 0,
            revision_floor: 0,
            pending: None,
            current: None,
            panel: Panel::new(),
        });
        Ok(())
    }

    /// Recheck the catalog even if the application video is still visible.
    pub fn check_workspace_scope(&self, stamp: FrameStamp) -> Result<(), Error> {
        self.validate_playback(stamp).map_err(|_| Error::Stale)?;
        let current = self.catalog.as_ref().ok_or(Error::Unavailable)?;
        if current.generation != stamp.generation {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Require the controller's existing catalog for a saved-application
    /// video invitation. Video cannot negotiate workspace access.
    pub fn check_workspace_attachment(&self, stamp: FrameStamp, token: &str) -> Result<(), Error> {
        self.check_workspace_scope(stamp)?;
        if self.catalog.as_ref().is_none_or(|c| c.attachment != token) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn workspaces(&mut self) -> Result<&mut Catalog, Error> {
        self.catalog.as_mut().ok_or(Error::Unavailable)
    }
}

impl Catalog {
    fn start(&mut self, operation: Operation) -> Result<Request, Error> {
        if self.pending.is_some() {
            return Err(Error::Pending);
        }
        let request_id = self.next.checked_add(1).ok_or(Error::Invalid)?;
        let request = Request {
            attachment: self.attachment.clone(),
            generation: self.generation,
            request_id,
            operation,
        };
        if serde_json::to_vec(&request)
            .map_err(|_| Error::Invalid)?
            .len()
            > MAX_REQUEST_BYTES
        {
            return Err(Error::TooLarge);
        }
        self.next = request_id;
        self.panel.started(&request.operation);
        self.pending = Some(request.clone());
        Ok(request)
    }

    pub fn list(&mut self) -> Result<Request, Error> {
        self.start(Operation::List {})
    }

    /// The caller can retry an interrupted write only with the original ID,
    /// body and attachment. There is no cross-attachment offline outbox.
    pub fn retry(&self) -> Option<&Request> {
        self.pending.as_ref()
    }

    pub fn entries(&self) -> Result<&[Entry], Error> {
        Ok(&self.snapshot()?.entries)
    }

    pub(super) fn snapshot(&self) -> Result<&Response, Error> {
        self.current.as_ref().ok_or(Error::RefreshRequired)
    }

    pub(super) fn find(&self, id: u64) -> Result<&Entry, Error> {
        self.entries()?
            .iter()
            .find(|e| e.id == id)
            .ok_or(Error::Missing)
    }

    pub fn save(
        &mut self,
        id: Option<u64>,
        workspace: Workspace,
        layout: Option<Layout>,
    ) -> Result<Request, Error> {
        let expected_revision = self.snapshot()?.revision;
        if let Some(id) = id {
            self.find(id)?;
        }
        workspace.validate().map_err(|_| Error::Invalid)?;
        if let Some(layout) = &layout {
            layout.validate(&workspace).map_err(|_| Error::Invalid)?;
        }
        self.start(Operation::Save {
            expected_revision,
            id,
            workspace,
            layout,
        })
    }

    /// Capture one settled placement change. An unchanged arrangement costs
    /// no request and never advances the remote revision.
    pub fn autosave(&mut self, id: u64, layout: Layout) -> Result<Option<Request>, Error> {
        let item = self.find(id)?;
        if self.pending.is_some() {
            return Err(Error::Pending);
        }
        if item.layout.as_ref() == Some(&layout) {
            return Ok(None);
        }
        self.save(Some(id), item.workspace.clone(), Some(layout))
            .map(Some)
    }

    pub(super) fn discard_superseded_autosave(
        &mut self,
        ticket: super::panel::AutosaveTicket,
    ) -> Result<(), Error> {
        if self.check_autosave(ticket).is_ok() {
            return Err(Error::Invalid);
        }
        self.pending = None;
        self.panel.ready();
        Ok(())
    }

    pub fn delete(&mut self, id: u64) -> Result<Request, Error> {
        self.find(id)?;
        self.start(Operation::Delete {
            expected_revision: self.snapshot()?.revision,
            id,
        })
    }

    /// Never apply the result of an older connection's operation. A rejected
    /// or malformed snapshot cannot advance the acknowledged revision.
    pub fn receive(&mut self, sent: &Request, response: Response) -> Result<(), Error> {
        if self.pending.as_ref() != Some(sent)
            || response.request_id != sent.request_id
            || response.generation != self.generation
        {
            return Err(Error::Stale);
        }
        // The reply belongs to this operation. If validation fails, its
        // mutation may still have committed or the approved apps may have
        // changed. Drop private entries and allow only a fresh list.
        self.pending = None;
        let selection = self.panel.autosave.take();
        let previous = selection
            .as_ref()
            .and_then(|s| self.find(s.id).ok().cloned());
        self.current = None;
        self.panel.failed();
        let revision_ok = match &sent.operation {
            Operation::List {} => response.revision >= self.revision_floor,
            Operation::Save {
                expected_revision, ..
            }
            | Operation::Delete {
                expected_revision, ..
            } => expected_revision.checked_add(1) == Some(response.revision),
        };
        let mut ids = BTreeSet::new();
        if !revision_ok
            || response.entries.len() > MAX_WORKSPACES
            || response.entries.iter().any(|entry| {
                entry.id == 0
                    || entry.id > response.revision
                    || !ids.insert(entry.id)
                    || entry.workspace.validate().is_err()
                    || entry
                        .layout
                        .as_ref()
                        .is_some_and(|layout| layout.validate(&entry.workspace).is_err())
            })
        {
            return Err(Error::Invalid);
        }
        match &sent.operation {
            Operation::Save {
                id,
                workspace,
                layout,
                ..
            } => {
                let target = id.unwrap_or(response.revision);
                if !response.entries.iter().any(|item| {
                    item.id == target
                        && &item.workspace == workspace
                        && (layout.is_none() || &item.layout == layout)
                }) {
                    return Err(Error::Invalid);
                }
            }
            Operation::Delete { id, .. } if ids.contains(id) => return Err(Error::Invalid),
            _ => {}
        }
        self.revision_floor = response.revision;
        self.current = Some(response);
        self.panel.ready();
        self.reconcile_autosave(selection, previous.as_ref(), &sent.operation);
        Ok(())
    }

    pub fn restore(
        &self,
        id: u64,
        displays: &[Display],
        running: &[u64],
        mode: RestoreMode,
    ) -> Result<Restore, Error> {
        self.find(id)?
            .plan_restore(self.snapshot()?.revision, displays, running, mode)
            .map_err(|_| Error::Invalid)
    }
}

impl WorkSession {
    /// After a conflict keep the attachment but require a new list before
    /// editing. Authorization refusals discard all cached private content.
    pub fn workspace_refused(&mut self, sent: &Request, code: ErrorCode) -> Result<(), Error> {
        let catalog = self.workspaces()?;
        if catalog.pending.as_ref() != Some(sent) {
            return Err(Error::Stale);
        }
        catalog.pending = None;
        catalog.panel.refused(code);
        match code {
            ErrorCode::RevisionConflict | ErrorCode::NotFound => catalog.current = None,
            ErrorCode::TooLarge | ErrorCode::InvalidRequest | ErrorCode::InvalidValue => {}
            _ => {
                self.catalog = None;
                self.catalog_retired = true;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_native_api::workspace::Template;

    #[test]
    fn a_missing_save_result_drops_private_entries_and_allows_only_a_fresh_list() {
        let mut catalog = Catalog {
            attachment: "attachment".into(),
            generation: 7,
            next: 0,
            revision_floor: 0,
            pending: None,
            current: None,
            panel: Panel::new(),
        };
        let workspace = Workspace {
            name: "Notes".into(),
            template: Template::Office,
            applications: vec![],
        };
        let list = catalog.list().unwrap();
        let mut response = Response {
            generation: 7,
            request_id: list.request_id,
            revision: 5,
            entries: vec![Entry {
                id: 2,
                workspace: workspace.clone(),
                layout: None,
            }],
        };
        catalog.receive(&list, response.clone()).unwrap();

        let save = catalog.save(Some(2), workspace, None).unwrap();
        assert_eq!(catalog.receive(&list, response.clone()), Err(Error::Stale));
        assert_eq!(catalog.retry(), Some(&save));
        assert_eq!(catalog.entries().unwrap().len(), 1);
        response.request_id = save.request_id;
        response.revision += 1;
        response.entries.clear();
        assert_eq!(
            catalog.receive(&save, response.clone()),
            Err(Error::Invalid)
        );
        assert_eq!(catalog.retry(), None);
        assert_eq!(catalog.entries(), Err(Error::RefreshRequired));
        assert_eq!(catalog.delete(2), Err(Error::RefreshRequired));

        // Keep the last confirmed revision even without its private content.
        let refresh = catalog.list().unwrap();
        response.request_id = refresh.request_id;
        response.revision = 4;
        assert_eq!(
            catalog.receive(&refresh, response.clone()),
            Err(Error::Invalid)
        );
        let refresh = catalog.list().unwrap();
        response.request_id = refresh.request_id;
        response.revision = 6;
        catalog.receive(&refresh, response).unwrap();
        assert!(catalog.entries().unwrap().is_empty());
    }
}
