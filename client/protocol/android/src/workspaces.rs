//! Android Work navigation and workspace controls. Choosing a home page is
//! independent of the session. Only the native controller can register a
//! connection. Java receives a projected view and can submit strictly typed
//! edits, never a host token or an attachment grant.

use crate::{native_api, slab::Slab};
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::{jboolean, jlong, jstring},
};
use nightjar_core::workspaces::WorkspaceConnection;
use nightjar_policy::workstation::{
    home::{self, Destination},
    panel::{Action, WorkspaceUi},
};
use std::sync::Arc;

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeOpenWorkHome(
    _: JNIEnv,
    _: JClass,
    work_available: jboolean,
    last_work: jboolean,
) -> jboolean {
    jboolean::from(home::resolve(work_available != 0, last_work != 0) == Destination::Work)
}

static PANELS: Slab<WorkspaceConnection> = Slab::new();

/// Owned by the native session. Dropping it invalidates Java's handle even
/// if the Activity still has a queued callback for this PC.
pub struct WorkspaceRegistration(i64);

impl WorkspaceRegistration {
    pub fn new(connection: Arc<WorkspaceConnection>) -> Self {
        Self(PANELS.insert_arc(connection))
    }
    pub fn handle(&self) -> i64 {
        self.0
    }
}

impl Drop for WorkspaceRegistration {
    fn drop(&mut self) {
        PANELS.remove(self.0);
    }
}

#[cfg(test)]
pub(crate) fn is_registered(handle: i64) -> bool {
    PANELS.get(handle).is_some()
}

fn call(panel: &dyn WorkspaceUi, input: &str) -> Option<String> {
    match input {
        "view" => {}
        "open" => {
            let _ = panel.open();
        }
        // A 128-byte name plus escaping, template and local IDs fits here.
        data if data.len() <= 2048 => {
            let action = serde_json::from_str::<Action>(data).ok()?;
            let _ = panel.submit(action);
        }
        _ => return None,
    }
    serde_json::to_string(&panel.view()?).ok()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeWorkspacePanel(
    mut env: JNIEnv,
    _: JClass,
    handle: jlong,
    input: JString,
) -> jstring {
    let Some(connection) = PANELS.get(handle) else {
        return std::ptr::null_mut();
    };
    native_api::string(&mut env, &input)
        .and_then(|input| call(connection.as_ref(), &input))
        .filter(|_| PANELS.get(handle).is_some())
        .and_then(|view| env.new_string(view).ok())
        .map_or(std::ptr::null_mut(), |view| view.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_policy::workstation::{
        catalog::Error,
        panel::{Intent, State, View},
    };
    use std::cell::Cell;

    #[derive(Default)]
    struct Panel {
        submitted: Cell<usize>,
        autosave: Cell<bool>,
    }
    impl WorkspaceUi for Panel {
        fn view(&self) -> Option<View> {
            Some(View {
                version: "77".into(),
                state: State::Ready,
                entries: vec![nightjar_policy::workstation::panel::Item {
                    key: "5".into(),
                    name: "Desk".into(),
                    template: nightjar_policy::http::native_api::workspace::Template::General,
                    apps: 0,
                    displays: 1,
                    autosave: self.autosave.get(),
                }],
                can_save: false,
                can_restore: false,
                can_update: true,
            })
        }
        fn open(&self) -> Result<(), Error> {
            Ok(())
        }
        fn submit(&self, action: Action) -> Result<(), Error> {
            assert_eq!(action.version, "77");
            match action.action {
                Intent::Rename { key, name } if key == "5" && name == "更新" => {}
                Intent::Autosave { key, enabled } if key == "5" => self.autosave.set(enabled),
                _ => panic!("unexpected action"),
            }
            self.submitted.set(self.submitted.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn only_a_bounded_ui_action_can_cross_the_bridge() {
        let panel = Panel::default();
        assert_eq!(call(&panel, "open"), call(&panel, "view"));
        for bad in [
            r#"{"version":"77","action":{"op":"rename","key":"5","name":"x","path":"x"}}"#,
            r#"{"version":"77","action":{"op":"refresh"},"attachment":"private"}"#,
            r#"{"action":{"op":"grant"}}"#,
            &"x".repeat(2049),
        ] {
            assert!(call(&panel, bad).is_none());
        }
        let result = call(
            &panel,
            r#"{"version":"77","action":{"op":"rename","key":"5","name":"更新"}}"#,
        )
        .unwrap();
        assert_eq!(panel.submitted.get(), 1);
        assert!(result.contains("ready") && !result.contains("更新"));
        assert!(PANELS.get(-1).is_none());
    }

    #[test]
    fn autosave_crosses_the_panel_bridge_only_as_an_explicit_boolean() {
        let panel = Panel::default();
        for bad in [
            r#"{"version":"77","action":{"op":"autosave","key":"5"}}"#,
            r#"{"version":"77","action":{"op":"autosave","key":"5","enabled":"true"}}"#,
            r#"{"version":"77","action":{"op":"autosave","key":"5","enabled":true,"layout":{}}}"#,
        ] {
            assert!(call(&panel, bad).is_none());
        }
        assert_eq!(panel.submitted.get(), 0);
        for enabled in [true, false] {
            let action = serde_json::json!({
                "version": "77", "action": {"op": "autosave", "key": "5", "enabled": enabled}
            });
            let response = call(&panel, &action.to_string()).unwrap();
            let view: serde_json::Value = serde_json::from_str(&response).unwrap();
            assert_eq!(view["entries"][0]["autosave"], enabled);
        }
        assert_eq!(panel.submitted.get(), 2);
    }
}
