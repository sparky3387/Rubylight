//! Scripted in-memory port tests for the host input status and close protocol.

use super::super::{decode, encode};
use super::*;
use std::collections::VecDeque;

const KEY: [u8; 16] = [0x5a; 16];
const INITIAL_SEQUENCE: u64 = 40;
const OPEN_SEQUENCE: u64 = INITIAL_SEQUENCE + 1;
const STREAM: u64 = OPEN_SEQUENCE;
const FIRST_STATUS: u64 = OPEN_SEQUENCE + 1;
const IMAGE: u64 = 42;

type Worker = Arc<Mutex<Option<Exchange<Script>>>>;

enum Action {
    Reply(Vec<u8>),
    SendErr,
    ReceiveErr,
}

struct ScriptState {
    actions: VecDeque<Action>,
    inbound: Option<Result<Vec<u8>>>,
    sent: Vec<Vec<u8>>,
}

#[derive(Clone)]
struct Script(Arc<Mutex<ScriptState>>);

impl Script {
    fn new(actions: impl IntoIterator<Item = Action>) -> Self {
        Self(Arc::new(Mutex::new(ScriptState {
            actions: actions.into_iter().collect(),
            inbound: None,
            sent: Vec::new(),
        })))
    }
}

impl Port for Script {
    fn try_send(&mut self, data: &[u8]) -> Result<bool> {
        let mut state = self.0.lock().unwrap();
        state.sent.push(data.to_owned());
        match state.actions.pop_front() {
            Some(Action::Reply(bytes)) => {
                state.inbound = Some(Ok(bytes));
                Ok(true)
            }
            Some(Action::ReceiveErr) => {
                state.inbound = Some(Err(ProviderError::Unavailable));
                Ok(true)
            }
            Some(Action::SendErr) | None => Err(ProviderError::Unavailable),
        }
    }

    fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
        let mut state = self.0.lock().unwrap();
        state.inbound.take().transpose()
    }
}

fn reply(sequence: u64, body: Reply) -> Action {
    Action::Reply(encode(KEY, sequence, body).unwrap())
}

fn opened(actions: impl IntoIterator<Item = Action>) -> (Worker, Script, Box<dyn Endpoint>) {
    let mut scripted = vec![reply(
        OPEN_SEQUENCE,
        Reply::InputOpened {
            stream: STREAM,
            supported: true,
        },
    )];
    scripted.extend(actions);
    let script = Script::new(scripted);
    let worker = Arc::new(Mutex::new(Some(Exchange {
        port: script.clone(),
        key: KEY,
        sequence: INITIAL_SEQUENCE,
        pending: None,
        captured: None,
        last_picture: Some(IMAGE),
    })));
    let endpoint = open(&worker)
        .unwrap()
        .expect("scripted worker opens an input endpoint");
    (worker, script, endpoint)
}

fn requests(script: &Script) -> Vec<serde_json::Value> {
    let state = script.0.lock().unwrap();
    state
        .sent
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let sequence = INITIAL_SEQUENCE + 1 + index as u64;
            let request = decode::<Request>(KEY, sequence, bytes).expect("valid request envelope");
            serde_json::to_value(request).unwrap()
        })
        .collect()
}

fn open_request() -> serde_json::Value {
    serde_json::json!({"op": "open_input", "image": IMAGE})
}

fn check_request() -> serde_json::Value {
    serde_json::json!({"op": "check_input", "stream": STREAM})
}

fn close_request() -> serde_json::Value {
    serde_json::json!({"op": "close_input", "stream": STREAM})
}

#[test]
fn active_status_keeps_route_live_and_explicit_close_is_sent_once() {
    let (worker, script, mut endpoint) = opened([
        reply(
            FIRST_STATUS,
            Reply::InputStatus {
                stream: STREAM,
                active: true,
            },
        ),
        reply(
            FIRST_STATUS + 1,
            Reply::InputStatus {
                stream: STREAM,
                active: true,
            },
        ),
        reply(FIRST_STATUS + 2, Reply::InputClosed { stream: STREAM }),
    ]);

    assert_eq!(endpoint.recheck_input(), Ok(true));
    assert_eq!(endpoint.recheck_input(), Ok(true));
    endpoint.close().unwrap();

    assert_eq!(
        requests(&script),
        vec![
            open_request(),
            check_request(),
            check_request(),
            close_request(),
        ]
    );
    assert!(worker.lock().unwrap().is_some());
}

#[test]
fn inactive_status_retires_route_without_sending_close() {
    let (worker, script, mut endpoint) = opened([reply(
        FIRST_STATUS,
        Reply::InputStatus {
            stream: STREAM,
            active: false,
        },
    )]);

    assert_eq!(endpoint.recheck_input(), Ok(false));
    assert_eq!(endpoint.recheck_input(), Err(ProviderError::Unavailable));
    assert_eq!(
        endpoint.deliver(Event::Move { x: 1, y: 2 }),
        Err(ProviderError::Unavailable)
    );
    endpoint.close().unwrap();

    assert_eq!(requests(&script), vec![open_request(), check_request()]);
    assert!(worker.lock().unwrap().is_some());
}

#[test]
fn dropping_live_route_sends_one_close_and_no_more() {
    let (worker, script, endpoint) =
        opened([reply(FIRST_STATUS, Reply::InputClosed { stream: STREAM })]);

    drop(endpoint);
    assert_eq!(requests(&script), vec![open_request(), close_request()]);
    drop(worker);
    assert_eq!(requests(&script), vec![open_request(), close_request()]);
}

#[test]
fn rejected_close_poisons_exchange_without_replay() {
    let (worker, script, endpoint) = opened([reply(
        FIRST_STATUS,
        Reply::InputClosed { stream: STREAM + 1 },
    )]);

    assert_eq!(endpoint.close(), Err(ProviderError::Unavailable));
    assert!(worker.lock().unwrap().is_none());
    assert_eq!(requests(&script), vec![open_request(), close_request()]);
}

#[test]
fn status_exchange_failures_poison_transport_and_never_replay_close() {
    let mut truncated = encode(
        KEY,
        FIRST_STATUS,
        Reply::InputStatus {
            stream: STREAM,
            active: true,
        },
    )
    .unwrap();
    truncated.pop();

    let failures = [
        (
            "wrong active stream",
            reply(
                FIRST_STATUS,
                Reply::InputStatus {
                    stream: STREAM + 1,
                    active: true,
                },
            ),
        ),
        (
            "wrong inactive stream",
            reply(
                FIRST_STATUS,
                Reply::InputStatus {
                    stream: STREAM + 1,
                    active: false,
                },
            ),
        ),
        (
            "wrong reply variant",
            reply(FIRST_STATUS, Reply::Checked {}),
        ),
        (
            "stale sequence",
            reply(
                FIRST_STATUS - 1,
                Reply::InputStatus {
                    stream: STREAM,
                    active: true,
                },
            ),
        ),
        ("malformed response", Action::Reply(b"not-json".to_vec())),
        ("truncated response", Action::Reply(truncated)),
        ("send transport error", Action::SendErr),
        ("receive transport error", Action::ReceiveErr),
    ];

    for (name, action) in failures {
        let (worker, script, mut endpoint) = opened([action]);

        assert_eq!(
            endpoint.recheck_input(),
            Err(ProviderError::Unavailable),
            "{name}"
        );
        assert!(
            worker.lock().unwrap().is_none(),
            "{name}: exchange was not poisoned"
        );
        assert_eq!(
            endpoint.recheck_input(),
            Err(ProviderError::Unavailable),
            "{name}: retired endpoint sent another check"
        );
        assert_eq!(
            endpoint.deliver(Event::Move { x: 1, y: 2 }),
            Err(ProviderError::Unavailable),
            "{name}: retired endpoint delivered input"
        );
        let _ = endpoint.close();
        assert_eq!(
            requests(&script),
            vec![open_request(), check_request()],
            "{name}: unexpected follow-up request"
        );
    }
}

#[test]
fn weak_worker_loss_does_not_send_requests() {
    let (worker, script, mut endpoint) = opened(Vec::<Action>::new());
    drop(worker);
    assert_eq!(endpoint.recheck_input(), Err(ProviderError::Unavailable));
    let _ = endpoint.close();
    assert_eq!(requests(&script), vec![open_request()]);

    let (worker, script, endpoint) = opened(Vec::<Action>::new());
    drop(worker);
    assert_eq!(endpoint.close(), Err(ProviderError::Unavailable));
    assert_eq!(requests(&script), vec![open_request()]);
}
