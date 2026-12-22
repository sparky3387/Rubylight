//! Paired Work controller sync, `POST /workstation/workspaces`. The current
//! attachment is checked independently of the caller's gaming permissions.

use crate::workspace::{Application, Display, Layout, RestorePlan, ValidationError, Workspace};
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/workstation/workspaces";
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_WORKSPACES: usize = 32;

/// One attachment's operations are serialized with increasing nonzero IDs.
/// Reuse an ID only for a verbatim retry. Keep the token out of debug logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub attachment: String,
    pub generation: u64,
    pub request_id: u64,
    pub operation: Operation,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("generation", &self.generation)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    List {},
    /// A missing id creates a workspace. Omitting layout preserves this
    /// device's geometry on edits. Other devices' geometry is never accepted.
    Save {
        expected_revision: u64,
        id: Option<u64>,
        workspace: Workspace,
        layout: Option<Layout>,
    },
    Delete {
        expected_revision: u64,
        id: u64,
    },
}

/// The revision covers the entire account catalog. Geometry is projected
/// only for the requesting device. There are no device IDs in the response.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub generation: u64,
    pub request_id: u64,
    pub revision: u64,
    pub entries: Vec<Entry>,
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response")
            .field("generation", &self.generation)
            .field("request_id", &self.request_id)
            .field("revision", &self.revision)
            .field("entries", &self.entries.len())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "reply::Entry")]
pub struct Entry {
    pub id: u64,
    pub workspace: Workspace,
    pub layout: Option<Layout>,
}

/// Resuming a live desktop only restores placement. Reopening absent
/// applications requires an explicit restore action and fresh host approval.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RestoreMode {
    Resume,
    Explicit,
}

/// A local placement proposal, never a launch capability or a sync operation.
#[derive(PartialEq, Eq)]
pub struct Restore {
    pub id: u64,
    pub revision: u64,
    pub screens: RestorePlan,
    pub reopen: Vec<Application>,
}

impl Entry {
    /// Both peers use their own observed displays and running applications.
    /// The host always supplies its own approved entry and device layout.
    pub fn plan_restore(
        &self,
        revision: u64,
        displays: &[Display],
        running: &[u64],
        mode: RestoreMode,
    ) -> Result<Restore, ValidationError> {
        let mut screens = match &self.layout {
            Some(layout) => layout.restore_for_displays(&self.workspace, displays)?,
            None => {
                self.workspace.validate()?;
                Layout::validate_displays(displays)?;
                RestorePlan {
                    layout: Layout {
                        displays: displays.to_vec(),
                        windows: Vec::new(),
                    },
                    remapped: Vec::new(),
                }
            }
        };
        if mode == RestoreMode::Resume {
            screens
                .layout
                .windows
                .retain(|w| running.contains(&w.app_id));
            screens.remapped.retain(|w| running.contains(&w.app_id));
        }
        let reopen = self
            .workspace
            .applications
            .iter()
            .copied()
            .filter(|app| mode == RestoreMode::Explicit && !running.contains(&app.id))
            .collect();
        Ok(Restore {
            id: self.id,
            revision,
            screens,
            reopen,
        })
    }
}

// Requests and durable storage use the strict workspace model. On reads,
// project only known fields at every nesting level so additive v1 metadata
// is ignored and can never be echoed into a later save.
mod reply {
    use crate::workspace::{self, Orientation, Template, WindowState};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct Entry {
        id: u64,
        workspace: Workspace,
        layout: Option<Layout>,
    }

    #[derive(Deserialize)]
    struct Workspace {
        name: String,
        template: Template,
        applications: Vec<Application>,
    }

    #[derive(Deserialize)]
    struct Layout {
        displays: Vec<Display>,
        windows: Vec<Placement>,
    }

    // Constructing the strict types by field name makes a changed model
    // fail to compile until the corresponding read shape is updated.
    macro_rules! record {
        ($name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? }) => {
            #[derive(Deserialize)]
            struct $name { $($(#[$attr])* $field: $ty,)* }

            impl From<$name> for workspace::$name {
                fn from(value: $name) -> Self {
                    Self { $($field: value.$field,)* }
                }
            }
        };
    }

    record!(Application { id: u64, reopen: Option<u64> });
    record!(Display {
        id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_pct: u16,
        #[serde(default)]
        orientation: Orientation,
        #[serde(default)]
        primary: bool,
    });
    record!(Placement {
        app_id: u64,
        display_id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        #[serde(default)]
        state: WindowState,
        #[serde(default)]
        z_order: u16,
    });

    impl From<Entry> for super::Entry {
        fn from(entry: Entry) -> Self {
            Self {
                id: entry.id,
                workspace: workspace::Workspace {
                    name: entry.workspace.name,
                    template: entry.workspace.template,
                    applications: entry
                        .workspace
                        .applications
                        .into_iter()
                        .map(Into::into)
                        .collect(),
                },
                layout: entry.layout.map(|layout| workspace::Layout {
                    displays: layout.displays.into_iter().map(Into::into).collect(),
                    windows: layout.windows.into_iter().map(Into::into).collect(),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_is_strict_and_response_is_additive() {
        let mut body = json!({"attachment": "opaque-private-id", "generation": 2,
            "request_id": 3, "operation": {"op":"list"}});
        let request: Request = serde_json::from_value(body.clone()).unwrap();
        assert!(!format!("{request:?}").contains("opaque-private-id"));
        body["operation"]["device"] = json!("another");
        assert!(serde_json::from_value::<Request>(body.clone()).is_err());
        body["operation"] = json!({"op":"delete","expected_revision":42,"id":1});
        body["owner"] = json!(true);
        assert!(serde_json::from_value::<Request>(body).is_err());
        let mut response: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/workstation_workspaces.json"
        ))
        .unwrap();
        response["extra"] = json!(true);
        let parsed: Response = serde_json::from_value(response).unwrap();
        assert!(parsed.entries.is_empty());
    }

    #[test]
    fn nested_response_fields_are_additive_but_cannot_be_written_back() {
        let mut item = json!({
            "id": 1,
            "workspace": {
                "name": "Office", "template": "office", "applications": [{"id": 5}]
            },
            "layout": {
                "displays": [{"id": 6, "x": 0, "y": 0, "width": 800, "height": 600,
                    "scale_pct": 100, "primary": true}],
                "windows": [{"app_id": 5, "display_id": 6, "x": 0, "y": 0,
                    "width": 400, "height": 300}]
            }
        });
        let expected: Entry = serde_json::from_value(item.clone()).unwrap();
        for path in [
            "/workspace",
            "/workspace/applications/0",
            "/layout",
            "/layout/displays/0",
            "/layout/windows/0",
        ] {
            item.pointer_mut(path).unwrap()["future"] = json!({"unknown": true});
            let reply: Response = serde_json::from_value(json!({
                "generation": 2, "request_id": 3, "revision": 1, "entries": [item]
            }))
            .unwrap();
            assert_eq!(reply.entries, std::slice::from_ref(&expected));
            let request = json!({"attachment": "token", "generation": 2, "request_id": 4,
                "operation": {"op": "save", "expected_revision": 1, "id": 1,
                    "workspace": item["workspace"], "layout": item["layout"]}});
            assert!(serde_json::from_value::<Request>(request).is_err());
            item.pointer_mut(path)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("future");
        }
    }
}
