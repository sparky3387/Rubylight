//! Host AI agent safety HUD and remote human-supervision controls
//! (`workstation.agent` and `workstation.agent.action`, plus direct JNI exports
//! `nativeApiWorkstationAgentStatus` and `nativeApiWorkstationAgentAction`).

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jint, jstring};
use nightjar_core::http::native_api::workstation_agent::{
    WorkstationAgentAction, WorkstationAgentActionRequest, WorkstationAgentStatus,
};
use nightjar_core::http::{Error, HostClient};

use super::{argument_error, endpoint, error_envelope, ok, pooled_client, string};

/// The calls of `HostClient` workstation agent makes, so dispatch is testable without a host.
pub trait WorkstationAgentHost {
    fn workstation_agent_status(&self) -> Result<WorkstationAgentStatus, Error>;
    fn workstation_agent_action(
        &self,
        action: WorkstationAgentAction,
        request_id: Option<&str>,
    ) -> Result<WorkstationAgentStatus, Error>;
}

impl WorkstationAgentHost for HostClient {
    fn workstation_agent_status(&self) -> Result<WorkstationAgentStatus, Error> {
        HostClient::workstation_agent_status(self)
    }

    fn workstation_agent_action(
        &self,
        action: WorkstationAgentAction,
        request_id: Option<&str>,
    ) -> Result<WorkstationAgentStatus, Error> {
        HostClient::workstation_agent_action(self, action, request_id)
    }
}

fn parse_action_request(argument: &str) -> Result<WorkstationAgentActionRequest, String> {
    let trimmed = argument.trim();
    if trimmed.is_empty() {
        return Err("workstation agent: missing action".to_owned());
    }
    let mut parsed = if trimmed.starts_with('{') {
        serde_json::from_str::<WorkstationAgentActionRequest>(trimmed)
            .map_err(|e| format!("workstation agent: {e}"))?
    } else {
        let action = match trimmed {
            "approve" => WorkstationAgentAction::Approve,
            "deny" => WorkstationAgentAction::Deny,
            "pause" => WorkstationAgentAction::Pause,
            "takeover" => WorkstationAgentAction::Takeover,
            "reset" => WorkstationAgentAction::Reset,
            other => return Err(format!("workstation agent: unknown action {other:?}")),
        };
        WorkstationAgentActionRequest {
            action,
            request_id: None,
        }
    };
    parsed.request_id = parsed
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    if parsed.action == WorkstationAgentAction::Approve && parsed.request_id.is_none() {
        return Err(
            "workstation agent: approve requires a non-empty pending request_id".to_owned(),
        );
    }
    if parsed.action != WorkstationAgentAction::Approve {
        parsed.request_id = None;
    }
    Ok(parsed)
}

/// The envelope for a workstation agent operation, or `None` for any other.
pub fn execute(host: &dyn WorkstationAgentHost, op: &str, argument: &str) -> Option<String> {
    Some(match op {
        "workstation.agent" => ok(host.workstation_agent_status()),
        "workstation.agent.action" => match parse_action_request(argument) {
            Ok(req) => ok(host.workstation_agent_action(req.action, req.request_id.as_deref())),
            Err(message) => argument_error(message),
        },
        _ => return None,
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeApiWorkstationAgentStatus(
    mut env: JNIEnv,
    _: JClass,
    address: JString,
    http_port: jint,
    https_port: jint,
    server_certificate_pem: JString,
    unique_id: JString,
    client_certificate_der: JByteArray,
    client_private_key_pkcs8: JByteArray,
) -> jstring {
    let reply = (|| {
        let ep = endpoint(
            &mut env,
            &address,
            http_port,
            https_port,
            &server_certificate_pem,
            &unique_id,
            &client_certificate_der,
            &client_private_key_pkcs8,
        )?;
        Some(match pooled_client(&ep) {
            Ok(client) => ok(client.client().workstation_agent_status()),
            Err(error) => error_envelope(&error),
        })
    })()
    .unwrap_or_else(|| {
        error_envelope(&Error::InvalidArgument(
            "missing or invalid workstation agent status request".into(),
        ))
    });
    match env.new_string(reply) {
        Ok(reply) => reply.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_nativeApiWorkstationAgentAction(
    mut env: JNIEnv,
    _: JClass,
    address: JString,
    http_port: jint,
    https_port: jint,
    server_certificate_pem: JString,
    unique_id: JString,
    client_certificate_der: JByteArray,
    client_private_key_pkcs8: JByteArray,
    action: JString,
) -> jstring {
    let reply = (|| {
        let ep = endpoint(
            &mut env,
            &address,
            http_port,
            https_port,
            &server_certificate_pem,
            &unique_id,
            &client_certificate_der,
            &client_private_key_pkcs8,
        )?;
        let raw_action = string(&mut env, &action).unwrap_or_default();
        let parsed = match parse_action_request(&raw_action) {
            Ok(req) => req,
            Err(message) => return Some(argument_error(message)),
        };
        Some(match pooled_client(&ep) {
            Ok(client) => ok(client
                .client()
                .workstation_agent_action(parsed.action, parsed.request_id.as_deref())),
            Err(error) => error_envelope(&error),
        })
    })()
    .unwrap_or_else(|| {
        error_envelope(&Error::InvalidArgument(
            "missing or invalid workstation agent action request".into(),
        ))
    });
    match env.new_string(reply) {
        Ok(reply) => reply.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_core::http::native_api::error::{ApiError, ErrorCode};
    use nightjar_core::http::native_api::workstation_agent::WorkstationAgentState;
    use std::sync::Mutex;

    const SNAPSHOT: &str =
        include_str!("../../../native-api/tests/fixtures/workstation_agent.json");

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        deny_host_control: bool,
        stale_conflict: bool,
    }

    impl WorkstationAgentHost for Fake {
        fn workstation_agent_status(&self) -> Result<WorkstationAgentStatus, Error> {
            self.calls.lock().unwrap().push("status".into());
            Ok(serde_json::from_str(SNAPSHOT).unwrap())
        }

        fn workstation_agent_action(
            &self,
            action: WorkstationAgentAction,
            request_id: Option<&str>,
        ) -> Result<WorkstationAgentStatus, Error> {
            self.calls.lock().unwrap().push(match request_id {
                Some(id) => format!("action:{action:?}:{id}"),
                None => format!("action:{action:?}"),
            });
            if self.deny_host_control {
                return Err(Error::Api {
                    status: ErrorCode::HostControlRequired.status(),
                    error: Box::new(ApiError::new(
                        ErrorCode::HostControlRequired,
                        "Turn on Host control for this device in the Rubylight console.",
                    )),
                });
            }
            if self.stale_conflict {
                return Err(Error::Api {
                    status: ErrorCode::RevisionConflict.status(),
                    error: Box::new(ApiError::new(
                        ErrorCode::RevisionConflict,
                        "stale approval request_id",
                    )),
                });
            }
            let mut status: WorkstationAgentStatus = serde_json::from_str(SNAPSHOT).unwrap();
            match action {
                WorkstationAgentAction::Approve => {
                    status.state = WorkstationAgentState::Active;
                    status.active = true;
                    status.awaiting_approval = false;
                    status.pending_request_id = None;
                }
                WorkstationAgentAction::Deny | WorkstationAgentAction::Reset => {
                    status.state = WorkstationAgentState::Idle;
                    status.active = false;
                    status.paused = false;
                    status.awaiting_approval = false;
                    status.killed = false;
                    status.pending_request_id = None;
                }
                WorkstationAgentAction::Pause => {
                    status.state = WorkstationAgentState::Paused;
                    status.active = false;
                    status.paused = true;
                    status.cooldown_remaining_ms = 5_000;
                    status.pending_request_id = None;
                }
                WorkstationAgentAction::Takeover => {
                    status.state = WorkstationAgentState::Killed;
                    status.active = false;
                    status.killed = true;
                    status.pending_request_id = None;
                }
            }
            Ok(status)
        }
    }

    fn parse(envelope: Option<String>) -> serde_json::Value {
        serde_json::from_str(&envelope.expect("a workstation agent operation")).unwrap()
    }

    #[test]
    fn reads_status_runs_all_five_actions_and_rejects_bad_arguments() {
        let fake = Fake::default();
        let status = parse(execute(&fake, "workstation.agent", ""));
        assert_eq!(status["ok"]["available"], true);
        assert_eq!(status["ok"]["state"], "active");

        let paused = parse(execute(
            &fake,
            "workstation.agent.action",
            r#"{"action":"pause"}"#,
        ));
        assert_eq!(paused["ok"]["state"], "paused");
        assert_eq!(paused["ok"]["paused"], true);

        let killed = parse(execute(&fake, "workstation.agent.action", "takeover"));
        assert_eq!(killed["ok"]["state"], "killed");
        assert_eq!(killed["ok"]["killed"], true);

        let reset = parse(execute(&fake, "workstation.agent.action", "reset"));
        assert_eq!(reset["ok"]["state"], "idle");

        let approved = parse(execute(
            &fake,
            "workstation.agent.action",
            r#"{"action":"approve","request_id":"req-9"}"#,
        ));
        assert_eq!(approved["ok"]["state"], "active");

        let denied = parse(execute(&fake, "workstation.agent.action", "deny"));
        assert_eq!(denied["ok"]["state"], "idle");

        for bad in [
            "",
            "{}",
            "approve",
            r#"{"action":"approve"}"#,
            r#"{"action":"approve","request_id":"   "}"#,
            r#"{"action":"resume"}"#,
            r#"{"action":"pause","x":1}"#,
            "bogus",
        ] {
            let reply = parse(execute(&fake, "workstation.agent.action", bad));
            assert_eq!(reply["error"]["kind"], "invalid_argument", "{bad}");
        }
        assert_eq!(
            *fake.calls.lock().unwrap(),
            [
                "status",
                "action:Pause",
                "action:Takeover",
                "action:Reset",
                "action:Approve:req-9",
                "action:Deny",
            ]
        );

        let denied_host = Fake {
            deny_host_control: true,
            ..Fake::default()
        };
        let err = parse(execute(
            &denied_host,
            "workstation.agent.action",
            "takeover",
        ));
        assert_eq!(err["error"]["code"], "host_control_required");
        assert_eq!(err["error"]["http_status"], 403);

        let stale_host = Fake {
            stale_conflict: true,
            ..Fake::default()
        };
        let stale_err = parse(execute(
            &stale_host,
            "workstation.agent.action",
            r#"{"action":"approve","request_id":"req-1"}"#,
        ));
        assert_eq!(stale_err["error"]["code"], "revision_conflict");
        assert_eq!(stale_err["error"]["http_status"], 409);

        assert!(execute(&fake, "session", "").is_none());
    }
}
