//! Windows workstation feasibility checks. The default inventory is read-only.
//! A connection attempt requires an explicit command on a prepared test PC.
//! Neither a successful inventory nor a child connection proves isolation.

use anyhow::{Result, bail};
// One before window creation, two around the sequence, two per fixed step.
const INPUT_CONFIRMATIONS: u64 = 1 + 2 + 2 * 5;
const PATTERN_FRAMES: usize = 4;
// Before opening the synthetic window, around every validated picture,
// and after closing the encoder and capture.
const PATTERN_CONFIRMATIONS: u64 = 2 + 2 * PATTERN_FRAMES as u64;
// A fresh worker match before and after the late device and privacy checks.
const SETTINGS_CONFIRMATIONS: u64 = 2;
const SESSION_WATCH: &str = "session_events_v1";
const CHILD_SINK_WATCH: &str = "child_sink_v1";
const MAX_SPEAKER_SESSIONS: u8 = 8;
fn speaker_route(notices: u64, instances: u64, active: u64) -> &'static str {
    match (notices == instances, instances, active) {
        (true, 0, 0) => "no_provider_session",
        (true, 1.., 2..) => "provider_active",
        (true, 1.., 0) => "provider_idle",
        _ => "unconfirmed",
    }
}

const SPEAKER_PROPERTIES: &str = "virtual_speakers_property_change_v1";
const SPEAKER_WATCH: &str = "virtual_speakers_v1";
const MUTED_INVENTORY: &str = "muted_inventory_v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioTest {
    Attributed,
    MutedInventory,
    Speakers,
    Tone,
    ChildSink,
}

/// What to check after Windows signs in. A linked observation is the only
/// mode in which a child audio inventory can be requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionCheck {
    ConnectOnly,
    Observe,
    InspectFocus,
    InterruptSpeakers,
    Linked { audio: Option<AudioTest> },
}

#[cfg(any(windows, test))]
#[path = "workstation/action_watch.rs"]
mod action_watch;
#[path = "workstation/assess.rs"]
mod assess;
#[path = "workstation/attention.rs"]
mod attention;
#[path = "workstation/compare.rs"]
mod compare;
#[cfg(any(windows, test))]
#[path = "workstation/console_audio.rs"]
mod console_audio;
#[cfg(windows)]
#[path = "workstation/pattern.rs"]
mod pattern;
#[cfg(any(windows, test))]
#[path = "workstation/peaks.rs"]
mod peaks;
#[cfg(test)]
#[path = "workstation/round_trip.rs"]
mod round_trip;

#[cfg(windows)]
#[path = "workstation/connect.rs"]
mod connect;
#[cfg(windows)]
#[path = "workstation/endpoints.rs"]
mod endpoints;
#[cfg(windows)]
#[path = "workstation/input.rs"]
mod input;
#[cfg(windows)]
#[path = "workstation/link.rs"]
mod link;
#[cfg(windows)]
#[path = "workstation/observer.rs"]
mod observer;
#[cfg(windows)]
use butterpollo_win_io::workstation::rdp as workstation_server;

/// Worker exercises are mutually exclusive. Passive focus inspection cannot
/// open an input target, request a tone or start the capture fixture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerTest {
    Inventory,
    Pattern,
    Input,
    Tone,
    InspectFocus,
}

#[derive(Debug, PartialEq)]
enum Action {
    Inventory,
    AudioInventory,
    AudioGuard,
    Worker {
        link: Option<(u32, String)>,
        test: WorkerTest,
    },
    Connect {
        allow_prompt: bool,
        check: ConnectionCheck,
    },
}

/// Only the GUID suffix of a locally created pipe is accepted. A worker
/// cannot be directed to an arbitrary pipe, network path or program.
fn valid_link_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, ch)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
}

fn action(args: &[String]) -> Result<Action> {
    match args {
        [] => Ok(Action::Inventory),
        [arg] if arg == "inventory" => Ok(Action::Inventory),
        [arg] if arg == "audio-inventory" => Ok(Action::AudioInventory),
        [arg] if arg == "connect" => Ok(Action::Connect {
            allow_prompt: false,
            check: ConnectionCheck::ConnectOnly,
        }),
        [arg, flag] if arg == "audio-inventory" && flag == "--guard" => Ok(Action::AudioGuard),
        [arg, flag] if arg == "connect" && flag == "--prompt" => Ok(Action::Connect {
            allow_prompt: true,
            check: ConnectionCheck::ConnectOnly,
        }),
        [arg, flag, options @ ..]
            if arg == "observe" && matches!(flag.as_str(), "--automatic" | "--prompt") =>
        {
            let check = match options {
                [] => ConnectionCheck::Observe,
                [link] if link == "--link" => ConnectionCheck::Linked { audio: None },
                [link, interrupt]
                    if flag == "--automatic"
                        && link == "--link"
                        && interrupt == "--interrupt-speakers" =>
                {
                    ConnectionCheck::InterruptSpeakers
                }
                [link, inspect]
                    if flag == "--automatic"
                        && link == "--link"
                        && inspect == "--inspect-focus" =>
                {
                    ConnectionCheck::InspectFocus
                }
                [link, audio] if link == "--link" => ConnectionCheck::Linked {
                    audio: Some(match audio.as_str() {
                        "--silent-audio" => AudioTest::Attributed,
                        "--inspect-muted" => AudioTest::MutedInventory,
                        "--inspect-child-sink" if flag == "--automatic" => AudioTest::ChildSink,
                        "--inspect-tone" if flag == "--automatic" => AudioTest::Tone,
                        "--inspect-speakers" if flag == "--automatic" => AudioTest::Speakers,
                        _ => bail!("invalid linked observation option"),
                    }),
                },
                _ => bail!("invalid observation options"),
            };
            Ok(Action::Connect {
                allow_prompt: flag == "--prompt",
                check,
            })
        }
        [arg] if arg == "worker" => Ok(Action::Worker {
            link: None,
            test: WorkerTest::Inventory,
        }),
        [arg, flag, pid, id, options @ ..]
            if arg == "worker" && flag == "--link" && valid_link_id(id) =>
        {
            let Some(pid) = pid.parse::<u32>().ok().filter(|pid| *pid != 0) else {
                bail!("invalid local probe process")
            };
            let test = match options {
                [] => WorkerTest::Inventory,
                [arg] if arg == "--pattern" => WorkerTest::Pattern,
                [arg] if arg == "--input" => WorkerTest::Input,
                [arg] if arg == "--tone" => WorkerTest::Tone,
                [arg] if arg == "--inspect-focus" => WorkerTest::InspectFocus,
                _ => bail!("invalid worker options"),
            };
            Ok(Action::Worker {
                link: Some((pid, id.clone())),
                test,
            })
        }
        _ => bail!(
            "usage: workstation_probe [inventory | audio-inventory [--guard] | connect [--prompt] | observe (--automatic | --prompt) [--link [--silent-audio | --inspect-muted | --inspect-speakers | --interrupt-speakers | --inspect-tone | --inspect-child-sink | --inspect-focus]] | worker [--link PID ID [--pattern | --input | --tone | --inspect-focus]] | assess]"
        ),
    }
}

/// A desktop may still be accessible after its display has gone away.
/// The live worker also checks its WTS state before and after the exercise.
fn input_sample_ready(sample: &serde_json::Value) -> bool {
    let desktop = &sample["desktop"];
    sample["elapsed_ms"]
        .as_u64()
        .is_some_and(|ms| (10_000..=20_000).contains(&ms))
        && [
            "window_station_interactive",
            "thread_desktop_default",
            "input_desktop_available",
            "input_desktop_default",
            "thread_on_input_desktop",
            "receives_input",
        ]
        .iter()
        .all(|field| desktop[*field] == true)
        && desktop
            .get("open_input_desktop_hresult")
            .is_some_and(serde_json::Value::is_null)
        && sample["session_displays"]
            .as_array()
            .is_some_and(|displays| {
                !displays.is_empty()
                    && displays.iter().all(|display| {
                        ["width", "height"]
                            .iter()
                            .all(|field| display[*field].as_u64().is_some_and(|n| n > 0))
                    })
            })
}

#[cfg(windows)]
fn run(action: Action) -> Result<serde_json::Value> {
    use butterpollo_win_io::workstation::inventory;
    use serde_json::json;
    if matches!(action, Action::Worker { .. }) {
        observer::started()?;
    }
    let before = inventory()?;
    let caller_logon_known =
        butterpollo_win_io::workstation::ProbeLogon::observe(before.current_session_id).is_some();
    let mut report = json!({
        "inventory": before,
        "caller_logon_known": caller_logon_known,
        "isolation_verified": false,
    });
    match action {
        Action::AudioInventory | Action::AudioGuard => {
            anyhow::ensure!(
                before.console_session_id == Some(before.current_session_id)
                    && before.current_session_id != 0,
                "audio inventory requires the physical console"
            );
            let mut audio = json!({"audio": butterpollo_win_io::audio_route::workstation::inventory()?,
                "isolation_verified":false});
            if matches!(action, Action::AudioGuard) {
                audio["guard"] = endpoints::check_candidates();
            }
            return Ok(audio);
        }
        Action::Inventory => {
            report["game_controllers"] =
                json!(butterpollo_win_io::workstation::controllers::observe());
            report["rdp_preflight"] = match workstation_server::check() {
                Ok(()) => json!({"ready":true}),
                Err(error) => json!({"ready":false, "reason":format!("{error:#}")}),
            };
        }
        Action::Worker { link, test } => return observer::run(&before, link, test),
        Action::Connect {
            allow_prompt,
            check,
        } => {
            before.check_child_parent()?;
            workstation_server::check()?;
            report["connection"] = connect::run(allow_prompt, check)?;
            let after = inventory()?;
            anyhow::ensure!(
                after.console_session_id == before.console_session_id
                    && after
                        .sessions
                        .iter()
                        .any(|session| session.is_console_session
                            && session.connection_status
                                == butterpollo_win_io::workstation::ConnectionStatus::Active),
                "physical console changed or became inactive during the proof"
            );
            report["after"] = serde_json::to_value(after)?;
        }
    }
    Ok(report)
}

#[cfg(not(windows))]
fn run(_: Action) -> Result<serde_json::Value> {
    bail!("workstation_probe requires an interactive Windows host")
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let report = if matches!(args.as_slice(), [name] if name=="assess") {
        assess::read(std::io::stdin().lock())?
    } else {
        run(action(&args)?)?
    };
    println!("{report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_read_only_and_sign_in_is_explicit() {
        assert_eq!(action(&[]).unwrap(), Action::Inventory);
        assert!(action(&["observe".into()]).is_err());
        assert_eq!(
            action(&["observe".into(), "--prompt".into()]).unwrap(),
            Action::Connect {
                allow_prompt: true,
                check: ConnectionCheck::Observe,
            }
        );
        assert_eq!(
            action(&["worker".into()]).unwrap(),
            Action::Worker {
                link: None,
                test: WorkerTest::Inventory
            }
        );
        assert!(action(&["worker".into(), "extra".into()]).is_err());
        assert_eq!(action(&["inventory".into()]).unwrap(), Action::Inventory);
        assert_eq!(
            action(&["connect".into()]).unwrap(),
            Action::Connect {
                allow_prompt: false,
                check: ConnectionCheck::ConnectOnly,
            }
        );
        assert_eq!(
            action(&["connect".into(), "--prompt".into()]).unwrap(),
            Action::Connect {
                allow_prompt: true,
                check: ConnectionCheck::ConnectOnly,
            }
        );
    }

    #[test]
    fn only_a_local_rendezvous_is_accepted() {
        let id = "Bc112233-1111-2222-3333-444455556666";
        let args = |pid: &str, id: &str| {
            [
                "worker".into(),
                "--link".into(),
                String::from(pid),
                String::from(id),
            ]
        };
        assert_eq!(
            action(&args("32", id)).unwrap(),
            Action::Worker {
                link: Some((32, id.into())),
                test: WorkerTest::Inventory
            }
        );
        assert!(action(&args("0", id)).is_err());
        assert!(action(&["worker".into(), "--pattern".into()]).is_err());
        let mut linked = args("32", id).to_vec();
        assert!(action(&["worker".into(), "--tone".into()]).is_err());
        linked.push("--tone".into());
        assert!(matches!(
            action(&linked),
            Ok(Action::Worker {
                test: WorkerTest::Tone,
                ..
            })
        ));
        linked.push("--input".into());
        assert!(action(&linked).is_err());
        linked.remove(4);
        assert!(matches!(
            action(&linked),
            Ok(Action::Worker {
                test: WorkerTest::Input,
                ..
            })
        ));
        linked.push("--pattern".into());
        assert!(action(&linked).is_err());
        linked.remove(4);
        assert!(matches!(
            action(&linked),
            Ok(Action::Worker {
                test: WorkerTest::Pattern,
                ..
            })
        ));
        linked.push("unexpected".into());
        assert!(action(&linked).is_err());
        assert!(action(&args("32", "../other")).is_err());
        assert!(action(&args("32", &id.replace('-', "/"))).is_err());
        assert!(action(&["observe".into(), "--link".into()]).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a Windows console desktop, never sends input"]
    fn console_must_refuse_child_input() -> Result<()> {
        let current = butterpollo_win_io::process::current_session()?;
        anyhow::ensure!(
            current != 0 && current == butterpollo_win_io::process::console_session(),
            "expected the active test console"
        );
        let mut sample = super::endpoints::observe()?;
        sample["elapsed_ms"] = serde_json::json!(10000);
        // Even a ready desktop with a live display is the wrong station.
        anyhow::ensure!(
            super::input_sample_ready(&sample),
            "test desktop is not ready"
        );
        assert!(super::input::check_worker(current, current).is_err());
        assert!(super::input::check_worker(current, 0).is_err());
        assert!(super::input::check_worker(current, u32::MAX).is_err());
        assert!(super::input::check_worker(current, current.saturating_add(1)).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an idle interactive Windows graphics test machine"]
    fn owned_window_hardware_smoke() -> Result<()> {
        let report = super::pattern::run()?;
        println!("{report}");
        anyhow::ensure!(
            report["encoding"]["status"] == "encoded",
            "no hardware output"
        );
        Ok(())
    }

    #[test]
    fn audio_diagnostics_require_an_explicit_mode() {
        let parse =
            |args: &[&str]| action(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert_eq!(
            parse(&["audio-inventory", "--guard"]).unwrap(),
            Action::AudioGuard
        );
        for args in [
            &["observe", "--silent-audio"][..],
            &["observe", "--link", "--inspect-muted"],
            &["observe", "--prompt", "--inspect-muted"],
            &[
                "observe",
                "--prompt",
                "--link",
                "--inspect-muted",
                "--silent-audio",
            ],
            &["connect", "--prompt", "--inspect-muted"],
            &["connect", "--prompt", "--silent-audio"],
            &["observe", "--prompt", "--silent-audio"],
            &["worker", "--input"],
        ] {
            assert!(parse(args).is_err());
        }
    }

    #[test]
    fn passive_focus_requires_a_link_and_excludes_all_exercises() {
        let parse =
            |args: &[&str]| action(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        let id = "Bc112233-1111-2222-3333-444455556666";
        let flag = "--inspect-focus";
        assert_eq!(
            parse(&["observe", "--automatic", "--link", flag]).unwrap(),
            Action::Connect {
                allow_prompt: false,
                check: ConnectionCheck::InspectFocus
            }
        );
        assert_eq!(
            parse(&["worker", "--link", "32", id, flag]).unwrap(),
            Action::Worker {
                link: Some((32, id.into())),
                test: WorkerTest::InspectFocus
            }
        );
        assert!(parse(&["observe", "--automatic", flag]).is_err());
        assert!(parse(&["observe", "--prompt", "--link", flag]).is_err());
        assert!(parse(&["worker", flag]).is_err());
        for other in [
            "--input",
            "--tone",
            "--pattern",
            "--inspect-speakers",
            "--silent-audio",
            flag,
        ] {
            assert!(parse(&["worker", "--link", "32", id, flag, other]).is_err());
            assert!(parse(&["observe", "--automatic", "--link", other, flag]).is_err());
        }
    }

    #[test]
    fn interrupted_playback_is_exclusively_a_linked_automatic_silent_test() {
        let parse =
            |args: &[&str]| action(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        let flag = "--interrupt-speakers";
        assert_eq!(
            parse(&["observe", "--automatic", "--link", flag]).unwrap(),
            Action::Connect {
                allow_prompt: false,
                check: ConnectionCheck::InterruptSpeakers
            }
        );
        assert!(parse(&["observe", "--automatic", flag]).is_err());
        assert!(parse(&["observe", "--prompt", "--link", flag]).is_err());
        assert!(parse(&["connect", flag]).is_err());
        assert!(parse(&["worker", flag]).is_err());
        for other in [
            "--input",
            "--inspect-tone",
            "--pattern",
            "--inspect-focus",
            flag,
        ] {
            assert!(parse(&["observe", "--automatic", "--link", flag, other]).is_err());
        }
    }

    #[test]
    fn observation_never_infers_prompt_permission_from_audio_or_link() {
        let parse =
            |args: &[&str]| action(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        for (flag, mode) in [
            ("--inspect-speakers", AudioTest::Speakers),
            ("--inspect-tone", AudioTest::Tone),
            ("--inspect-child-sink", AudioTest::ChildSink),
        ] {
            assert!(parse(&["observe", "--prompt", "--link", flag]).is_err());
            assert!(parse(&["observe", "--automatic", flag]).is_err());
            assert!(parse(&["observe", "--automatic", "--link", flag, "--input"]).is_err());
            assert_eq!(
                parse(&["observe", "--automatic", "--link", flag]).unwrap(),
                Action::Connect {
                    allow_prompt: false,
                    check: ConnectionCheck::Linked { audio: Some(mode) }
                }
            );
        }
        for (flag, allow_prompt) in [("--automatic", false), ("--prompt", true)] {
            for (options, check) in [
                (&[][..], ConnectionCheck::Observe),
                (&["--link"], ConnectionCheck::Linked { audio: None }),
                (
                    &["--link", "--silent-audio"],
                    ConnectionCheck::Linked {
                        audio: Some(AudioTest::Attributed),
                    },
                ),
                (
                    &["--link", "--inspect-muted"],
                    ConnectionCheck::Linked {
                        audio: Some(AudioTest::MutedInventory),
                    },
                ),
            ] {
                let mut args = vec!["observe", flag];
                args.extend_from_slice(options);
                assert_eq!(
                    parse(&args).unwrap(),
                    Action::Connect {
                        allow_prompt,
                        check
                    }
                );
            }
            for extra in [
                "--prompt",
                "--automatic",
                "--inspect-muted",
                "--silent-audio",
            ] {
                assert!(parse(&["observe", flag, extra]).is_err());
            }
            assert!(parse(&["observe", flag, "--link", "--prompt"]).is_err());
            assert!(parse(&["observe", flag, "--link", "--automatic"]).is_err());
            assert!(
                parse(&[
                    "observe",
                    flag,
                    "--link",
                    "--inspect-muted",
                    "--silent-audio"
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn rejects_credentials_and_never_echoes_an_argument() {
        for args in [
            vec!["--prompt"],
            vec!["connect", "--password", "private"],
            vec!["inventory", "--prompt"],
            vec!["observe", "--automatic", "--link", "private"],
            vec!["observe", "--automatic", "--password", "private"],
            vec!["connect", "private"],
        ] {
            let args = args.into_iter().map(String::from).collect::<Vec<_>>();
            assert!(!action(&args).unwrap_err().to_string().contains("private"));
        }
    }
}
