//! Live mid-stream monitor switcher native API operations for Java (`session.displays` and
//! `session.displays.switch`): lists active host displays and moves the caller's eligible
//! active stream to a chosen display. [`super::request`] tries these before [`super::execute`].

use super::{argument_error, ok};
use nightjar_core::http::native_api::monitor_switch::{
    StreamDisplaysResponse, SwitchDisplayRequest,
};
use nightjar_core::http::{Error, HostClient};

/// The calls of `HostClient` monitor switching makes, so dispatch is testable without a host.
pub trait DisplaysHost {
    fn session_displays(&self) -> Result<StreamDisplaysResponse, Error>;
    fn switch_session_display(&self, name: &str) -> Result<StreamDisplaysResponse, Error>;
}

impl DisplaysHost for HostClient {
    fn session_displays(&self) -> Result<StreamDisplaysResponse, Error> {
        HostClient::session_displays(self)
    }

    fn switch_session_display(&self, name: &str) -> Result<StreamDisplaysResponse, Error> {
        HostClient::switch_session_display(self, name)
    }
}

/// The envelope for a monitor switcher operation, or `None` for any other.
pub fn execute(host: &dyn DisplaysHost, op: &str, argument: &str) -> Option<String> {
    Some(match op {
        "session.displays" => ok(host.session_displays()),
        "session.displays.switch" => match serde_json::from_str::<SwitchDisplayRequest>(argument) {
            Ok(req) if req.name.trim().is_empty() => {
                argument_error("monitor switch: display name must not be empty".to_owned())
            }
            Ok(req) => ok(host.switch_session_display(req.name.trim())),
            Err(e) => argument_error(format!("monitor switch: {e}")),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_core::http::native_api::error::{ApiError, ErrorCode};
    use std::sync::Mutex;

    const SNAPSHOT: &str = include_str!("../../../native-api/tests/fixtures/monitor_switch.json");

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        refuse: bool,
    }

    impl DisplaysHost for Fake {
        fn session_displays(&self) -> Result<StreamDisplaysResponse, Error> {
            self.calls.lock().unwrap().push("list".into());
            Ok(serde_json::from_str(SNAPSHOT).unwrap())
        }

        fn switch_session_display(&self, name: &str) -> Result<StreamDisplaysResponse, Error> {
            self.calls.lock().unwrap().push(format!("switch:{name}"));
            if self.refuse {
                return Err(Error::Api {
                    status: ErrorCode::NotFound.status(),
                    error: Box::new(ApiError::new(
                        ErrorCode::NotFound,
                        "There is no active display with that name.",
                    )),
                });
            }
            let mut resp: StreamDisplaysResponse = serde_json::from_str(SNAPSHOT).unwrap();
            resp.current_display = Some(name.to_owned());
            for display in &mut resp.displays {
                display.current = display.name.eq_ignore_ascii_case(name);
            }
            Ok(resp)
        }
    }

    fn parse(envelope: Option<String>) -> serde_json::Value {
        serde_json::from_str(&envelope.expect("a monitor switch operation")).unwrap()
    }

    #[test]
    fn lists_and_switches_displays_and_rejects_bad_arguments() {
        let fake = Fake::default();
        let list = parse(execute(&fake, "session.displays", ""));
        assert_eq!(list["ok"]["eligible"], true);
        assert_eq!(list["ok"]["displays"].as_array().unwrap().len(), 2);

        let switched = parse(execute(
            &fake,
            "session.displays.switch",
            r#"{"name":"\\\\.\\DISPLAY2"}"#,
        ));
        assert_eq!(switched["ok"]["current_display"], r"\\.\DISPLAY2");
        assert_eq!(switched["ok"]["displays"][1]["current"], true);

        for bad in ["", "{}", r#"{"name":"  "}"#, r#"{"name":"d1","extra":1}"#] {
            let reply = parse(execute(&fake, "session.displays.switch", bad));
            assert_eq!(reply["error"]["kind"], "invalid_argument", "{bad}");
        }
        assert_eq!(
            *fake.calls.lock().unwrap(),
            ["list", r"switch:\\.\DISPLAY2"]
        );

        let refused = Fake {
            refuse: true,
            ..Fake::default()
        };
        let reply = parse(execute(
            &refused,
            "session.displays.switch",
            r#"{"name":"\\\\.\\DISPLAY9"}"#,
        ));
        assert_eq!(reply["error"]["code"], "not_found");
        assert_eq!(reply["error"]["http_status"], 404);
        assert!(execute(&fake, "session", "").is_none());
    }
}
