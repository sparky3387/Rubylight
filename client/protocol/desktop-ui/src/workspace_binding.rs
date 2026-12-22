//! Bind the desktop panel to the current Work attachment. The session owns
//! the paired connection and requests repaints when the projected view changes.

use crate::workspaces::WorkspacePanel;
use nightjar_policy::workstation::panel::{State, WorkspaceUi};

impl WorkspacePanel {
    /// Returns false when no private workspace UI belongs on this frame.
    /// Losing the attachment also clears drafts and pending confirmations.
    pub fn show_bound(&mut self, ui: &mut egui::Ui, connection: Option<&dyn WorkspaceUi>) -> bool {
        let Some(connection) = connection else {
            self.show(ui, None);
            return false;
        };
        egui::ScrollArea::vertical()
            .id_salt("workspaces")
            .show(ui, |ui| self.show_on_page(ui, Some(connection), |_, _| {}))
            .inner
    }

    /// The launcher scrolls the PC header and workspace controls together. Draw its
    /// status from the same live view as the controls, including interrupted sessions.
    pub(crate) fn show_on_page(
        &mut self,
        ui: &mut egui::Ui,
        connection: Option<&dyn WorkspaceUi>,
        header: impl FnOnce(&mut egui::Ui, State),
    ) -> bool {
        let Some(connection) = connection else {
            self.show(ui, None);
            return false;
        };
        let mut view = connection.view();
        if view.as_ref().is_some_and(|v| v.state == State::Loading) {
            // Opening while the initial list is in flight is idempotent.
            let _ = connection.open();
            view = connection.view();
        }
        let Some(view) = view else {
            self.show(ui, None);
            return false;
        };
        header(ui, view.state);
        let selected = self.show(ui, Some(&view));
        if let Some(action) = selected {
            // An action may race a revocation or a topology change. The
            // connection checks the view version again under the session lock.
            if connection.submit(action).is_err() {
                self.show(ui, None);
            }
            ui.ctx().request_repaint();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_policy::workstation::{
        catalog::Error,
        panel::{Action, View},
    };
    use std::cell::Cell;

    struct Session(Cell<Option<State>>);
    impl WorkspaceUi for Session {
        fn view(&self) -> Option<View> {
            let state = self.0.get()?;
            Some(View {
                version: if state == State::Loading { "1" } else { "2" }.into(),
                state,
                can_save: false,
                can_restore: false,
                can_update: false,
                entries: Vec::new(),
            })
        }
        fn open(&self) -> Result<(), Error> {
            assert_eq!(self.0.replace(Some(State::Ready)), Some(State::Loading));
            Ok(())
        }
        fn submit(&self, _: Action) -> Result<(), Error> {
            panic!("displaying a panel must never send an edit")
        }
    }

    #[test]
    fn only_a_live_connection_can_display_the_panel() {
        let ctx = egui::Context::default();
        let mut panel = WorkspacePanel::default();
        let session = Session(Cell::new(Some(State::Loading)));
        let mut draw = |connection: Option<&dyn WorkspaceUi>, visible| {
            ctx.run_ui(Default::default(), |ui| {
                assert_eq!(panel.show_bound(ui, connection), visible);
            })
            .textures_delta
            .clear();
        };
        draw(None, false);
        draw(Some(&session), true);
        assert_eq!(session.0.get(), Some(State::Ready));
        draw(Some(&session), true);
        session.0.set(None);
        draw(Some(&session), false);
        draw(None, false);
    }
}
