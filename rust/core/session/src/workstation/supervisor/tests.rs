//! Exercise the real two-ended lifecycle without invoking Windows.
use super::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

const PIPE: &str = "919e2c47-be02-434d-9871-f662fbda9aad";

#[test]
fn helpers_are_exclusive_and_have_no_arbitrary_arguments() {
    let parse = |args: &[&str]| HelperArgs::parse(args.iter().map(OsString::from));
    assert!(parse(&["--config-dir", "here"]).unwrap().is_none());
    for (flag, role) in [
        ("--workstation-worker", Role::Worker),
        ("--workstation-owner", Role::Owner),
    ] {
        let args = parse(&[flag, "42", PIPE]).unwrap().unwrap();
        assert!(args.role == role && args.host == 42 && args.pipe == PIPE);
        for bad in [
            vec![flag],
            vec![flag, "0", PIPE],
            vec![flag, "+42", PIPE],
            vec![flag, "4294967296", PIPE],
            vec![flag, "42", "../abc"],
            vec![flag, "42", "00000000-0000-0000-0000-000000000000"],
            vec![flag, "42", "919e2c47-be02/434d-9871-f662fbda9aad"],
            vec!["--version", flag, "42", PIPE],
            vec![flag, "42", PIPE, "--config-dir", "x"],
            vec![flag, "42", PIPE, flag],
            vec!["--workstation-owner=42", PIPE],
        ] {
            assert!(parse(&bad).is_err());
        }
    }
}

fn req(sequence: u64, command: Command) -> Request {
    Request {
        generation: 4,
        sequence,
        command,
    }
}

#[test]
fn media_requires_the_bound_worker_and_its_original_generation() {
    let scope = bridge::ApprovalScope::new(
        crate::workstation::AttachmentId(uuid::Uuid::new_v4()),
        crate::workstation::PresentationId::new(),
    );
    let bind = |generation| Command::BindVideo {
        pipe: [4; 16],
        selection: Selection::new(generation, scope).unwrap(),
    };
    let enter = Command::Enter {
        parent: 1,
        child: 7,
    };
    let mut unbound = Responder::new(Role::Worker);
    assert!(unbound.answer(req(1, bind(4)), |_, _| panic!()).is_err());
    let mut owner = Responder::new(Role::Owner);
    owner
        .answer(
            req(
                1,
                Command::Open {
                    parent: 1,
                    prompt: false,
                },
            ),
            |_, _| Ok(Status::Connected { child: 7 }),
        )
        .unwrap();
    owner
        .answer(
            req(
                2,
                Command::Pin {
                    pid: 23,
                    created: 99,
                },
            ),
            |_, _| Ok(Status::Pinned { logon: 77 }),
        )
        .unwrap();
    assert!(owner.answer(req(3, bind(4)), |_, _| panic!()).is_err());
    let mut worker = Responder::new(Role::Worker);
    worker
        .answer(req(1, enter.clone()), |_, _| Ok(Status::Ready {}))
        .unwrap();
    worker
        .answer(req(2, bind(4)), |_, _| Ok(Status::VideoMissing {}))
        .unwrap();
    worker
        .answer(req(3, bind(4)), |_, _| Ok(Status::VideoBound {}))
        .unwrap();
    assert!(worker.answer(req(4, bind(5)), |_, _| panic!()).is_err());
    assert!(worker.finished());
}

#[test]
fn application_selection_is_private_to_one_worker_and_exact_catalog_reference() {
    let new_scope = || {
        ApprovalScope::new(
            crate::workstation::AttachmentId(uuid::Uuid::new_v4()),
            crate::workstation::PresentationId::new(),
        )
    };
    let scope = new_scope();
    let app = Application {
        id: 8,
        reopen: Some(19),
    };
    let select = |application| Command::SelectVideo { application, scope };
    let enter = Command::Enter {
        parent: 1,
        child: 7,
    };
    let ready = || {
        let mut worker = Responder::new(Role::Worker);
        worker
            .answer(req(1, enter.clone()), |_, _| Ok(Status::Ready {}))
            .unwrap();
        worker
    };
    for role in [Role::Owner, Role::Worker] {
        let mut endpoint = Responder::new(role);
        assert!(
            endpoint
                .answer(req(1, select(app)), |_, _| panic!())
                .is_err()
        );
    }
    for invalid in [
        Application { id: 0, ..app },
        Application {
            reopen: Some(0),
            ..app
        },
    ] {
        assert!(
            ready()
                .answer(req(2, select(invalid)), |_, _| panic!())
                .is_err()
        );
    }
    for key in ["path", "pid", "hwnd", "args"] {
        let mut message = serde_json::to_value(req(2, select(app))).unwrap();
        message["command"]["application"][key] = 100.into();
        assert!(serde_json::from_value::<Request>(message).is_err());
    }
    for (generation, audience, echoed) in [
        (5, scope, app),
        (4, new_scope(), app),
        (4, scope, Application { id: 9, ..app }),
        (
            4,
            scope,
            Application {
                reopen: None,
                ..app
            },
        ),
    ] {
        let status = Status::VideoSelected {
            application: echoed,
            selection: Selection::new(generation, audience)
                .unwrap()
                .for_application(app.id.try_into().unwrap()),
        };
        assert!(
            ready()
                .answer(req(2, select(app)), |_, _| Ok(status))
                .is_err()
        );
    }
    let mut worker = ready();
    worker
        .answer(req(2, select(app)), |_, _| Ok(Status::VideoMissing {}))
        .unwrap();
    let reply = worker
        .answer(req(3, select(app)), |generation, _| {
            Ok(Status::VideoSelected {
                application: app,
                selection: Selection::new(generation, scope)?
                    .for_application(app.id.try_into().unwrap()),
            })
        })
        .unwrap();
    assert!(serde_json::to_vec(&reply).unwrap().len() < 4096);
    worker
        .answer(req(4, Command::Check {}), |_, _| Ok(Status::Checked {}))
        .unwrap();
}

#[test]
fn wrong_role_invalid_targets_and_bad_sequence_never_call_the_platform() {
    let enter = Command::Enter {
        parent: 1,
        child: 7,
    };
    let open = Command::Open {
        parent: 1,
        prompt: false,
    };
    for (role, r) in [
        (Role::Owner, req(1, enter.clone())),
        (Role::Worker, req(1, open.clone())),
        (Role::Owner, req(1, Command::End {})),
        (Role::Worker, req(1, Command::Stop {})),
        (
            Role::Owner,
            req(
                1,
                Command::Open {
                    parent: 0,
                    prompt: true,
                },
            ),
        ),
        (
            Role::Worker,
            req(
                1,
                Command::Enter {
                    parent: 1,
                    child: 1,
                },
            ),
        ),
        (Role::Worker, req(2, enter.clone())),
        (
            Role::Owner,
            Request {
                generation: 0,
                ..req(1, open.clone())
            },
        ),
    ] {
        let mut endpoint = Responder::new(role);
        assert!(endpoint.answer(r, |_, _| panic!()).is_err());
        assert!(endpoint.finished());
    }
    for bad in [
        req(1, enter.clone()),
        req(3, Command::Check {}),
        req(2, Command::End {}),
        Request {
            generation: 3,
            ..req(2, Command::Check {})
        },
    ] {
        let mut endpoint = Responder::new(Role::Worker);
        endpoint
            .answer(req(1, enter.clone()), |_, _| Ok(Status::Ready {}))
            .unwrap();
        assert!(endpoint.answer(bad, |_, _| panic!()).is_err());
        assert!(
            endpoint
                .answer(req(2, Command::Check {}), |_, _| panic!())
                .is_err()
        );
    }
}

#[test]
fn envelopes_are_strict_and_bounded() {
    let mut value = serde_json::to_value(req(1, Command::Check {})).unwrap();
    value["command"]["extra"] = true.into();
    assert!(serde_json::from_value::<Request>(value).is_err());
    for raw in [
        r#"{"generation":1,"sequence":1,"command":{"op":"open","parent":1,"prompt":false,"extra":"x"}}"#,
        r#"{"generation":1,"sequence":1,"command":{"op":"run"}}"#,
        r#"{"generation":1,"sequence":1,"command":{"op":"end"},"extra":2}"#,
    ] {
        assert!(serde_json::from_str::<Request>(raw).is_err());
    }
    let raw = serde_json::to_vec(&req(
        u64::MAX,
        Command::Pin {
            pid: u32::MAX,
            created: u64::MAX,
        },
    ))
    .unwrap();
    assert!(raw.len() < 256);
}

#[derive(Default)]
struct State {
    apps: RefCell<Vec<u64>>,
    events: RefCell<Vec<&'static str>>,
    fail: Cell<&'static str>,
    open_error: Cell<Option<ProviderError>>,
    verifies: Cell<usize>,
    account: Cell<Option<&'static str>>,
}
impl State {
    fn event(&self, event: &'static str) -> Result<()> {
        self.events.borrow_mut().push(event);
        require(self.fail.get() != event)
    }
}
struct Fake(Rc<State>);
struct Handle(Role, Responder, Rc<State>);
impl Channel for Handle {
    fn exchange(&mut self, request: Request) -> Result<Reply> {
        let bytes = serde_json::to_vec(&request).unwrap();
        assert!(bytes.len() <= 4096);
        let request: Request = serde_json::from_slice(&bytes).unwrap();
        let original = request.command();
        let state = &self.2;
        let mut reply = self.1.answer(request, |generation, command| {
            assert_eq!(generation, 4);
            let (step, status) = match command {
                Command::Open {
                    parent: 1,
                    prompt: true,
                } => ("open", Status::Connected { child: 7 }),
                Command::Enter {
                    parent: 1,
                    child: 7,
                } => ("enter", Status::Ready {}),
                Command::Pin {
                    pid: 31,
                    created: 110,
                } => (
                    "pin",
                    Status::Pinned {
                        logon: if state.fail.get() == "logon" { 2 } else { 44 },
                    },
                ),
                Command::Check {} => (
                    if self.0 == Role::Owner {
                        "parent_check"
                    } else {
                        "child_check"
                    },
                    Status::Checked {},
                ),
                Command::ProvisionApplication { approval } => {
                    ("provision", Status::Provisioned { key: approval.key })
                }
                Command::WithdrawApplication { key } => ("withdraw", Status::Withdrawn { key }),
                Command::Stop {} => ("stop", Status::Stopped {}),
                Command::End {} => ("end", Status::Ended {}),
                _ => panic!("unexpected operation"),
            };
            state.event(step)?;
            if step == "open"
                && let Some(error) = state.open_error.take()
            {
                return Err(error);
            }
            Ok(status)
        })?;
        match (state.fail.get(), original) {
            ("stale_approval", Command::ProvisionApplication { .. }) => reply.sequence -= 1,
            ("lost_withdrawal", Command::WithdrawApplication { .. }) => {
                return Err(ProviderError::Unavailable);
            }
            ("wrong_end", Command::End {}) => reply.status = Status::Checked {},
            ("lost_end", Command::End {}) => return Err(ProviderError::Unavailable),
            ("stale", Command::Check {}) => reply.sequence -= 1,
            ("different", Command::Check {}) => reply.generation += 1,
            _ => {}
        }
        Ok(serde_json::from_slice(&serde_json::to_vec(&reply).unwrap()).unwrap())
    }
    fn reap(&mut self) -> Result<()> {
        self.2.event(if self.0 == Role::Owner {
            "reap_owner"
        } else {
            "reap_worker"
        })
    }
}
const STAMP: WorkerStamp = WorkerStamp {
    pid: 31,
    created: 110,
    logon: 44,
};
const PAIR: ChildSessions = ChildSessions {
    parent: 1,
    child: 7,
};
impl Launcher for Fake {
    type Handle = Handle;
    fn owner(&mut self) -> Result<(Handle, u32)> {
        self.0.event("owner")?;
        Ok((
            Handle(Role::Owner, Responder::new(Role::Owner), self.0.clone()),
            1,
        ))
    }
    fn worker(&mut self, _: &Handle, pair: ChildSessions) -> Result<(Handle, WorkerStamp)> {
        assert_eq!(pair, PAIR);
        self.0.event("worker")?;
        Ok((
            Handle(Role::Worker, Responder::new(Role::Worker), self.0.clone()),
            STAMP,
        ))
    }
    fn verify(
        &self,
        _: &Handle,
        _: &Handle,
        pair: ChildSessions,
        stamp: WorkerStamp,
    ) -> Result<AccountKey> {
        assert_eq!(pair, PAIR);
        assert!(stamp == STAMP);
        let n = self.0.verifies.get();
        self.0.verifies.set(n + 1);
        self.0.event(if n.is_multiple_of(2) {
            "before"
        } else {
            "after"
        })?;
        let user = self.0.account.get().unwrap_or("user-1");
        let observed = if self.0.fail.get() == "different_account" && n % 2 == 1 {
            "user-2"
        } else {
            user
        };
        AccountKey::from_verified_pair(observed, observed)
    }
    fn application_ids(&self) -> Vec<u64> {
        self.0.apps.borrow().clone()
    }
    fn provision(&self, worker: &Handle, id: u64) -> Result<Provision> {
        assert!(worker.0 == Role::Worker);
        assert!(self.0.verifies.get() >= 2);
        self.0.event("duplicate")?;
        Ok(fixture_provision(id))
    }
    fn forget_application(&mut self, id: u64) {
        self.0.apps.borrow_mut().retain(|other| *other != id);
    }
    fn verify_closed(&self, _: &Handle) -> Result<()> {
        self.0.event("closed")
    }
}
fn fixture() -> (SupervisedDesktop<Fake>, Rc<State>) {
    let s = Rc::new(State::default());
    (SupervisedDesktop::new(Fake(s.clone()), true), s)
}

#[test]
fn fresh_logins_keep_only_the_same_verified_accounts_catalog_scope() {
    assert!(AccountKey::from_verified_pair("", "").is_err());
    assert!(AccountKey::from_verified_pair("user-1", "user-2").is_err());
    let login = |user| {
        let (mut d, state) = fixture();
        state.account.set(Some(user));
        d.connect(4).unwrap();
        let session = d.session_evidence(4).unwrap();
        assert_eq!(session.target.account, session.console_account);
        assert!(!session.console_account.contains(user));
        d.end(4).unwrap();
        session.target.account
    };
    let key = login("user-1");
    assert_eq!(key, login("user-1"));
    assert_ne!(key, login("user-2"));
}

#[test]
fn account_changes_within_or_between_observations_retire_evidence() {
    for midway in [true, false] {
        let (mut d, state) = fixture();
        d.connect(4).unwrap();
        if midway {
            state.fail.set("different_account");
        } else {
            state.account.set(Some("user-2"));
        }
        assert!(d.session_evidence(4).is_err());
        state.account.set(None);
        state.fail.set("");
        assert!(d.session_evidence(4).is_err());
        d.end(4).unwrap();
    }
}

#[test]
fn each_worker_operation_checks_both_helpers_inside_one_fresh_system_bracket() {
    let (mut d, state) = fixture();
    d.connect(4).unwrap();
    let original = d.pinned_worker(4).unwrap();
    for pass in [true, false, true] {
        state.events.borrow_mut().clear();
        let result = d.with_checked_worker(4, PAIR, |pin| {
            assert_eq!(pin, original.as_ref());
            state.event("operation")?;
            require(pass)
        });
        assert_eq!(result.is_ok(), pass);
        assert_eq!(
            *state.events.borrow(),
            [
                "before",
                "child_check",
                "parent_check",
                "operation",
                "child_check",
                "parent_check",
                "after"
            ]
        );
        assert_eq!(d.pinned_worker(4).unwrap(), original);
    }
    d.end(4).unwrap();
}

#[test]
fn worker_operation_never_returns_data_or_revives_pins_after_boundary_loss() {
    for (failure, during) in [
        ("before", false),
        ("child_check", false),
        ("parent_check", false),
        ("different_account", false),
        ("child_check", true),
        ("parent_check", true),
        ("after", true),
        ("different_account", true),
    ] {
        let (mut d, state) = fixture();
        d.connect(4).unwrap();
        if !during {
            if failure == "different_account" {
                state.account.set(Some("user-2"));
            } else {
                state.fail.set(failure);
            }
        }
        let mut entered = false;
        let result = d.with_checked_worker(4, PAIR, |_| {
            entered = true;
            state.fail.set(failure);
            Ok(123)
        });
        assert_eq!(entered, during);
        assert!(result.is_err());
        state.account.set(None);
        state.fail.set("");
        assert!(d.pinned_worker(4).is_err());
        assert!(d.with_checked_worker::<()>(4, PAIR, |_| panic!()).is_err());
        assert!(d.session_evidence(4).is_err());
        d.end(4).unwrap();
    }
}

#[test]
fn startup_checks_both_helpers_and_survives_repeated_observations() {
    let (mut d, s) = fixture();
    assert!(d.connect(0).is_err());
    assert_eq!(d.connect(4).unwrap(), PAIR);
    assert_eq!(
        *s.events.borrow(),
        [
            "owner",
            "open",
            "worker",
            "pin",
            "enter",
            "before",
            "child_check",
            "parent_check",
            "after"
        ]
    );
    let evidence = d.session_evidence(4).unwrap();
    assert!(evidence.verify().is_ok());
    assert!(d.end(5).is_err() && d.recheck(3).is_err() && d.connect(6).is_err());
    assert_eq!(d.session_evidence(4).unwrap(), evidence);
    s.events.borrow_mut().clear();
    d.end(4).unwrap();
    d.end(4).unwrap();
    assert!(d.recheck(4).is_err() && d.connect(4).is_err());
    assert_eq!(
        *s.events.borrow(),
        ["stop", "reap_worker", "end", "reap_owner", "closed"]
    );
}

#[test]
fn partial_start_can_only_roll_back_owned_resources() {
    for fail in [
        "owner",
        "open",
        "worker",
        "enter",
        "pin",
        "logon",
        "before",
        "parent_check",
        "child_check",
        "after",
    ] {
        let (mut d, s) = fixture();
        s.fail.set(fail);
        assert!(d.connect(4).is_err(), "{fail}");
        s.fail.set("");
        assert!(d.recheck(4).is_err() && d.end(5).is_err());
        d.end(4).unwrap();
        let events = s.events.borrow();
        assert_eq!(events.contains(&"end"), fail != "owner");
        if matches!(fail, "pin" | "logon") {
            assert!(!events.contains(&"enter"));
            assert!(!events.contains(&"stop"));
            assert!(events.ends_with(&["reap_worker", "end", "reap_owner", "closed"]));
        }
        assert_eq!(
            events.contains(&"reap_worker"),
            !matches!(fail, "owner" | "open" | "worker")
        );
    }
}

#[test]
fn replacement_lost_checks_or_stale_replies_permanently_fence_the_generation() {
    for fail in [
        "stale",
        "different",
        "child_check",
        "parent_check",
        "before",
        "after",
    ] {
        let (mut d, s) = fixture();
        d.connect(4).unwrap();
        s.fail.set(fail);
        assert!(d.recheck(4).is_err());
        s.fail.set("");
        assert!(d.session_evidence(4).is_err());
        d.end(4).unwrap();
    }
}

#[test]
fn only_explicit_cleanup_sends_end_and_lost_acknowledgement_is_never_replayed() {
    let (mut d, s) = fixture();
    d.connect(4).unwrap();
    drop(d);
    assert!(!s.events.borrow().contains(&"end"));
    for fail in [
        "reap_worker",
        "reap_owner",
        "closed",
        "lost_end",
        "wrong_end",
    ] {
        let (mut d, s) = fixture();
        d.connect(4).unwrap();
        s.fail.set(fail);
        assert!(d.end(4).is_err());
        assert_eq!(s.events.borrow().contains(&"end"), fail != "reap_worker");
        s.fail.set("");
        assert!(d.recheck(4).is_err());
        let uncertain = matches!(fail, "wrong_end" | "lost_end");
        assert_eq!(d.end(4).is_err(), uncertain);
        if uncertain {
            assert!(d.owner.is_none() && d.worker.is_none());
            assert!(d.connect(5).is_err());
        }
        assert_eq!(s.events.borrow().iter().filter(|e| **e == "end").count(), 1);
    }
}

#[test]
fn launch_requests_require_a_bound_worker_and_ordinary_refusal_preserves_it() {
    let scope = ApprovalScope::new(
        crate::workstation::AttachmentId(uuid::Uuid::new_v4()),
        crate::workstation::PresentationId::new(),
    );
    let command = Command::ApplicationLaunch {
        request: LaunchRequest::Prepare {
            application_id: 8,
            scope,
        },
    };
    for role in [Role::Owner, Role::Worker] {
        assert!(
            Responder::new(role)
                .answer(req(1, command.clone()), |_, _| panic!())
                .is_err()
        );
    }
    let mut worker = Responder::new(Role::Worker);
    worker
        .answer(
            req(
                1,
                Command::Enter {
                    parent: 1,
                    child: 7,
                },
            ),
            |_, _| Ok(Status::Ready {}),
        )
        .unwrap();
    worker
        .answer(req(2, command.clone()), |_, _| {
            Ok(Status::ApplicationLaunch {
                reply: LaunchReply::Unavailable {},
            })
        })
        .unwrap();
    worker
        .answer(req(3, Command::Check {}), |_, _| Ok(Status::Checked {}))
        .unwrap();
    assert!(worker.answer(req(2, command), |_, _| panic!()).is_err());
    assert!(worker.finished());
}

fn fixture_provision(id: u64) -> Provision {
    use butterpollo_media_policy::{rtsp::Negotiated, workstation::app_video::AppVideo};
    let negotiated = Negotiated {
        whole_frames: true,
        ..Default::default()
    };
    let config = butterpollo_config::config::Config::parse(
        "encoder = qsv\nprivate_setting = omitted_value\n",
    )
    .unwrap();
    let video = AppVideo::project(&negotiated, &config).unwrap();
    Provision::new(id, 4, [id as u8; 32], video).unwrap()
}

#[test]
fn provision_is_worker_only_bounded_strict_and_bound_to_one_receipt() {
    let app = fixture_provision(u64::MAX);
    let command = Command::ProvisionApplication {
        approval: Box::new(app.clone()),
    };
    let bytes = serde_json::to_string(&Request {
        generation: u64::MAX,
        sequence: u64::MAX,
        command: command.clone(),
    })
    .unwrap();
    assert!(bytes.len() <= 4096 && !bytes.contains("omitted_value"));
    let encoded = serde_json::to_value(req(2, command.clone())).unwrap();
    for field in ["path", "args", "pid", "host", "password"] {
        let mut bad = encoded.clone();
        bad["command"]["approval"][field] = 3.into();
        assert!(serde_json::from_value::<Request>(bad).is_err());
    }
    for role in [Role::Owner, Role::Worker] {
        let mut helper = Responder::new(role);
        assert!(
            helper
                .answer(req(1, command.clone()), |_, _| panic!())
                .is_err()
        );
    }
    let mut owner = Responder::new(Role::Owner);
    owner
        .answer(
            req(
                1,
                Command::Open {
                    parent: 1,
                    prompt: false,
                },
            ),
            |_, _| Ok(Status::Connected { child: 7 }),
        )
        .unwrap();
    owner
        .answer(req(2, Command::Pin { pid: 3, created: 7 }), |_, _| {
            Ok(Status::Pinned { logon: 4 })
        })
        .unwrap();
    assert!(
        owner
            .answer(req(3, command.clone()), |_, _| panic!())
            .is_err()
    );
    for handle in [0, 1, 2, 7, u64::MAX - 3, u64::MAX] {
        let mut bad = encoded.clone();
        bad["command"]["approval"]["handle"] = handle.into();
        let mut worker = Responder::new(Role::Worker);
        worker
            .answer(
                req(
                    1,
                    Command::Enter {
                        parent: 1,
                        child: 7,
                    },
                ),
                |_, _| Ok(Status::Ready {}),
            )
            .unwrap();
        assert!(
            worker
                .answer(serde_json::from_value(bad).unwrap(), |_, _| panic!())
                .is_err()
        );
    }
    let other = fixture_provision(u64::MAX);
    assert!(phase_after(4, command.clone(), Status::Provisioned { key: other.key }).is_err());
    assert!(phase_after(4, command, Status::Withdrawn { key: app.key }).is_err());
    let mut approvals = Approvals::default();
    approvals.insert(&app).unwrap();
    assert!(approvals.withdraw(other.key).is_err());
    approvals.withdraw(app.key).unwrap();
    assert!(approvals.insert(&other).is_err());
    assert!(approvals.withdraw(app.key).is_err());
    let mut reused = fixture_provision(7);
    reused.key = app.key;
    assert!(approvals.insert(&reused).is_err());
    assert!(approvals.insert(&fixture_provision(255)).is_err());
}

#[test]
fn partial_or_unacknowledged_provision_never_publishes_worker_and_rolls_back() {
    for fail in [
        "duplicate",
        "provision",
        "stale_approval",
        "duplicate_id",
        "alias",
        "capacity",
    ] {
        let (mut host, state) = fixture();
        *state.apps.borrow_mut() = match fail {
            "duplicate_id" => vec![7, 7],
            "alias" => vec![7, 263],
            "capacity" => (1..=MAX_APPLICATIONS as u64 + 1).collect(),
            _ => vec![7],
        };
        state.fail.set(fail);
        assert!(host.connect(4).is_err(), "{fail}");
        assert!(host.pinned_worker(4).is_err());
        assert!(host.recheck(4).is_err());
        host.end(4).unwrap();
        let events = state.events.borrow();
        assert!(events.ends_with(&["reap_worker", "end", "reap_owner", "closed"]));
        if fail == "capacity" {
            assert!(!events.contains(&"duplicate"));
        }
    }
}

#[test]
fn local_withdrawal_is_generation_bound_and_lost_ack_retires_the_worker() {
    for fail in ["", "lost_withdrawal"] {
        let (mut host, state) = fixture();
        *state.apps.borrow_mut() = vec![7, 8];
        host.connect(4).unwrap();
        let key = host.approval(4, 7).unwrap();
        assert!(host.withdraw_application(5, key).is_err());
        state.fail.set(fail);
        assert_eq!(host.withdraw_application(4, key).is_ok(), fail.is_empty());
        assert!(host.withdraw_application(4, key).is_err());
        assert!(host.approval(4, 7).is_none());
        assert!(host.approval(4, 8).is_some());
        assert_eq!(&*state.apps.borrow(), &[8]);
        assert_eq!(host.recheck(4).is_ok(), fail.is_empty());
        host.end(4).unwrap();
    }
}

#[test]
fn refusal_reason_propagates_fixed_codes_and_strips_arbitrary_diagnostics() {
    for reason in [
        RefusalReason::ClipboardHistory,
        RefusalReason::ChildMicrophone,
    ] {
        let mut worker = Responder::new(Role::Worker);
        let reply = worker
            .answer(
                req(
                    1,
                    Command::Enter {
                        parent: 1,
                        child: 7,
                    },
                ),
                |_, _| Err(reason.into_error()),
            )
            .unwrap();
        assert!(reply.is_refused());
        assert_eq!(reply.refusal_reason(), Some(reason));
        let wire = serde_json::to_string(&reply).unwrap();
        assert!(wire.contains(&format!("\"{}\"", reason.code())));
        let decoded: Reply = serde_json::from_str(&wire).unwrap();
        assert_eq!(decoded.refusal_reason(), Some(reason));
    }

    // Arbitrary OS/identity strings must never cross the helper pipe.
    let mut secret_worker = Responder::new(Role::Worker);
    let stripped = secret_worker
        .answer(
            req(
                1,
                Command::Enter {
                    parent: 1,
                    child: 7,
                },
            ),
            |_, _| Err(ProviderError::failed("S-1-5-21-secret-user-sid")),
        )
        .unwrap();
    assert!(stripped.is_refused());
    assert_eq!(stripped.refusal_reason(), None);
    let stripped_wire = serde_json::to_string(&stripped).unwrap();
    assert!(!stripped_wire.contains("secret"));
    assert!(!stripped_wire.contains("reason"));
}

#[test]
fn owner_open_refusal_round_trips_only_fixed_reasons_and_still_allows_cleanup() {
    for reason in [
        RefusalReason::OwnerConsole,
        RefusalReason::OwnerControl,
        RefusalReason::OwnerSignIn,
        RefusalReason::OwnerIdentity,
        RefusalReason::OwnerRedirection,
        RefusalReason::OwnerPlayback,
        RefusalReason::OwnerMicrophone,
        RefusalReason::OwnerSecurityKey,
    ] {
        let (mut desktop, state) = fixture();
        state.open_error.set(Some(reason.into_error()));
        assert_eq!(serde_json::to_value(reason).unwrap(), reason.code());
        assert_eq!(desktop.connect(4), Err(reason.into_error()));
        desktop.end(4).unwrap();
        assert_eq!(
            *state.events.borrow(),
            ["owner", "open", "end", "reap_owner", "closed"]
        );
    }
    // A non-allowlisted error must produce the same reasonless refusal
    // as an older helper, even if its text begins with a valid code.
    let (mut desktop, state) = fixture();
    state.open_error.set(Some(ProviderError::failed(
        r"owner_sign_in C:\Users\private",
    )));
    assert_eq!(desktop.connect(4), Err(ProviderError::Unavailable));
    desktop.end(4).unwrap();
}
