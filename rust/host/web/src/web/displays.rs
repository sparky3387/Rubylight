//! Display layout, recovery, and HDR API handlers.

use anyhow::Context;
use butterpollo_session::state;
use butterpollo_stream::state::Shared;
use serde_json::{Value, json};

pub(super) fn handle(
    h: &Shared,
    method: &str,
    uri: &axum::http::Uri,
    data: &Value,
) -> anyhow::Result<Value> {
    let path = uri.path();
    Ok(match (method, path) {
        ("GET", "/api/display/golden_status") => butterpollo_stream::maintenance::golden_status(
            h,
            uri.query().is_some_and(|q| q.contains("compare_current=1")),
        )?,
        ("POST", "/api/display/export_golden") => {
            butterpollo_stream::maintenance::capture_golden(h)?
        }
        ("POST", "/api/display/restore_golden") => {
            butterpollo_stream::maintenance::restore_golden(h)?
        }
        ("POST", "/api/reset-display-device-persistence") => {
            reset_persistence(h, butterpollo_win_display::display_recovery::reset)?
        }
        ("DELETE", "/api/display/golden") => {
            let path = h.directory.join("display-baseline-rust.json");
            let exists = path.exists();
            if exists {
                std::fs::remove_file(path)?;
            }
            state::atomic_write(
                &h.directory.join("display-baseline-disabled"),
                b"legacy baseline import disabled\n",
            )?;
            json!({"status":true,"deleted":exists})
        }
        ("POST", "/api/display/terminate_virtual") => {
            butterpollo_stream::runtime::release_displays(h);
            json!({"status":true})
        }
        ("GET", "/api/privacy-curtain") => {
            let mut value = serde_json::to_value(h.privacy_curtain.snapshot(true))?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("status".into(), Value::Bool(true));
            }
            value
        }
        ("POST", "/api/privacy-curtain/dismiss") => {
            h.privacy_curtain.emergency_dismiss(&h.directory);
            let mut value = serde_json::to_value(h.privacy_curtain.snapshot(true))?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("status".into(), Value::Bool(true));
            }
            value
        }
        ("POST", "/api/privacy-curtain/mode") => {
            let raw = data
                .get("mode")
                .and_then(Value::as_str)
                .context("mode is required (off, blank, or poster)")?;
            let mode = match raw.trim().to_ascii_lowercase().as_str() {
                "off" => butterpollo_config::config::PrivacyCurtainMode::Off,
                "blank" => butterpollo_config::config::PrivacyCurtainMode::Blank,
                "poster" => butterpollo_config::config::PrivacyCurtainMode::Poster,
                other => anyhow::bail!("unsupported privacy curtain mode: {other}"),
            };
            let mut value = serde_json::to_value(h.privacy_curtain.set_mode(mode, &h.directory))?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("status".into(), Value::Bool(true));
            }
            value
        }
        ("POST", "/api/display/arrange") => arrange_displays(h, data)?,
        ("GET", "/api/clients/display-layout") => butterpollo_stream::remote_display::snapshot(h)?,
        ("PUT", "/api/clients/display-layout") => {
            butterpollo_stream::remote_display::save(h, data)?
        }
        ("GET", "/api/health/vulkan-hdr-layer") => butterpollo_win_graphics::vulkan::status(
            h.config.read().unwrap().boolean("vulkan_hdr_layer", true),
        ),
        ("POST", "/api/health/vulkan-hdr-layer/register") => {
            butterpollo_win_graphics::vulkan::register(true)?;
            butterpollo_win_graphics::vulkan::status(
                h.config.read().unwrap().boolean("vulkan_hdr_layer", true),
            )
        }
        ("GET", "/api/clients/hdr-profiles") => {
            let path = std::path::PathBuf::from(
                std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
            )
            .join("System32/spool/drivers/color");
            let mut profiles: Vec<_> = std::fs::read_dir(path)?.filter_map(Result::ok).filter(|e| e.path().extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("icc") || s.eq_ignore_ascii_case("icm"))).take(1024).map(|e|json!({"filename":e.file_name().to_string_lossy(),"added_ms":e.metadata().ok().and_then(|m|m.created().ok()).and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_millis()).unwrap_or(0)})).collect();
            profiles.sort_by_key(|p| std::cmp::Reverse(p["added_ms"].as_u64().unwrap_or(0)));
            json!({"status":true,"profiles":profiles})
        }
        ("GET", "/api/display-devices") => {
            let monitors = butterpollo_win_io::input::on_input_desktop(
                butterpollo_win_display::display::monitors,
            )
            .map_err(|error| anyhow::anyhow!("Windows display enumeration failed ({error:#}). If Windows is at the sign-in screen or an RDP session was disconnected, sign in to and unlock the console session, then retry"))?;
            // With where each display sits (read-only: the console draws its display map from it).
            serde_json::to_value(butterpollo_win_display::display::placed(&monitors))?
        }
        ("GET", "/api/framegen/edid-refresh") => {
            let query: std::collections::HashMap<_, _> =
                url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
                    .into_owned()
                    .collect();
            let hint = ["device_id", "device", "id", "display"]
                .into_iter()
                .find_map(|key| query.get(key).filter(|value| !value.trim().is_empty()))
                .context("device_id query parameter is required")?;
            let mut targets = query
                .get("targets")
                .map(|text| {
                    text.split(',')
                        .filter_map(|value| value.trim().parse::<u32>().ok())
                        .filter(|hz| *hz > 0 && *hz <= 4000)
                        .take(64)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if targets.is_empty() {
                targets = vec![120, 180, 240, 288];
            }
            butterpollo_win_display::display::edid_refresh(hint, &targets)?
        }
        _ => return Err(anyhow::anyhow!("unknown API endpoint")),
    })
}

/// Recovery puts the physical layout back and switches virtual displays off,
/// so it runs only while nothing streams, launches or tears down, with the
/// launch gate held so no launch starts meanwhile.
fn reset_persistence(
    h: &Shared,
    reset: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<Value> {
    let _gate = match butterpollo_stream::power_action::idle_or_busy(h) {
        Ok(gate) => gate,
        Err(butterpollo_session::power_action::Busy::Ending)
            if butterpollo_stream::display_session::displays_settling() =>
        {
            anyhow::bail!(
                "the last stream's display layout is still going back; try again in a few seconds"
            );
        }
        Err(_) => anyhow::bail!(
            "end every stream and quit the running app before resetting display persistence; a launch, teardown or controller session may still be in progress"
        ),
    };
    reset()?;
    Ok(json!({"status":true}))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ArrangeRequest {
    displays: Vec<butterpollo_media_policy::topology::ProposedPosition>,
    #[serde(default = "default_true")]
    save_client_layout: bool,
}

fn default_true() -> bool {
    true
}

/// RAII guard that releases every temporary display-recovery position entry written
/// during an interactive arrangement, even if a later entry fails mid-loop.
struct RecoveryJournalGuard<F: FnMut(&str)> {
    ids: Vec<String>,
    release: F,
}

impl<F: FnMut(&str)> RecoveryJournalGuard<F> {
    fn new(release: F) -> Self {
        Self {
            ids: Vec::new(),
            release,
        }
    }

    fn record(&mut self, id: String) {
        self.ids.push(id);
    }
}

impl<F: FnMut(&str)> Drop for RecoveryJournalGuard<F> {
    fn drop(&mut self) {
        for id in &self.ids {
            (self.release)(id);
        }
    }
}

/// Whether an active stream or display-arrangement lease already owns crash-recovery entries.
fn stream_holds_displays(h: &Shared) -> bool {
    butterpollo_win_display::display_arrangement::has_active_lease()
        || h.sessions
            .lock()
            .unwrap()
            .active
            .values()
            .any(|s| !s.stopping())
}

/// Validate and apply an interactive display arrangement through Windows CCD,
/// taking a crash-safe snapshot before moving monitors and persisting per-device
/// coordinates for any active virtual displays.
fn arrange_displays(h: &Shared, data: &Value) -> anyhow::Result<Value> {
    let request: ArrangeRequest =
        serde_json::from_value(data.clone()).context("invalid display arrangement request")?;
    arrange_displays_with(
        h,
        &request.displays,
        request.save_client_layout,
        || {
            butterpollo_win_io::input::on_input_desktop(|| {
                butterpollo_win_display::display::Topology::query()?.nodes()
            })
        },
        |validated| {
            // Sample after `h.launch_transition` is held by `arrange_displays_with` to avoid
            // TOCTOU races against a stream launch starting or ending concurrently.
            let journal_positions = !stream_holds_displays(h);
            butterpollo_win_io::input::on_input_desktop(|| {
                let before = butterpollo_win_display::display::Snapshot::capture()
                    .context("failed to capture display snapshot before arranging")?;
                let current_monitors = butterpollo_win_display::display::monitors()?;
                // Only write/release display_recovery entries when no active stream holds displays;
                // during an active stream we never clobber or erase the stream's pre-stream baseline
                // (synchronous CCD failures still restore `before`).
                let mut journal = RecoveryJournalGuard::new(|id: &str| {
                    let _ = butterpollo_win_display::display_recovery::release_position(id);
                });
                if journal_positions {
                    for node in validated {
                        if let Some(old) =
                            before.nodes.iter().find(|n| n.device_id == node.device_id)
                            && old.desired_position != node.desired_position
                            && let Some(mon) = current_monitors
                                .iter()
                                .find(|m| m.device_id == node.device_id)
                        {
                            butterpollo_win_display::display_recovery::position(
                                &node.device_id,
                                &mon.display_name,
                                old.desired_position,
                                node.desired_position,
                            )?;
                            journal.record(node.device_id.clone());
                        }
                    }
                }
                let positions: std::collections::BTreeMap<_, _> = validated
                    .iter()
                    .map(|n| (n.device_id.clone(), n.desired_position))
                    .collect();
                let applied = butterpollo_win_display::display::Topology::query()
                    .and_then(|mut t| t.set_positions(&positions));
                if let Err(error) = applied {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "applying interactive display arrangement failed; restoring previous snapshot"
                    );
                    let _ = before.restore();
                    return Err(error);
                }
                drop(journal);
                if let Err(error) = butterpollo_win_display::display::Topology::save_current() {
                    tracing::debug!(
                        error = %format!("{error:#}"),
                        "saving arranged display layout to Windows database failed"
                    );
                }
                let monitors = butterpollo_win_display::display::monitors()?;
                let placed =
                    serde_json::to_value(butterpollo_win_display::display::placed(&monitors))?;
                Ok((placed, monitors))
            })
        },
        |validated, monitors| {
            butterpollo_stream::remote_display::remember_placements_from_arranged_with_monitors(
                h, validated, monitors,
            )
        },
    )
}

fn arrange_displays_with<M>(
    h: &Shared,
    proposed: &[butterpollo_media_policy::topology::ProposedPosition],
    save_client_layout: bool,
    query_nodes: impl FnOnce() -> anyhow::Result<Vec<butterpollo_media_policy::topology::Node>>,
    apply_positions: impl FnOnce(
        &[butterpollo_media_policy::topology::Node],
    ) -> anyhow::Result<(Value, M)>,
    remember_clients: impl FnOnce(
        &[butterpollo_media_policy::topology::Node],
        &M,
    ) -> anyhow::Result<usize>,
) -> anyhow::Result<Value> {
    let Ok(_gate) = h.launch_transition.try_lock() else {
        anyhow::bail!(
            "a stream launch or display change is already in progress; try again shortly"
        );
    };
    if butterpollo_stream::display_session::displays_settling() {
        anyhow::bail!(
            "the last stream's display layout is still going back; try again in a few seconds"
        );
    }
    let current = query_nodes()?;
    let validated = butterpollo_media_policy::topology::validate_arrangement(&current, proposed)?;
    let (displays, monitors) = apply_positions(&validated)?;
    let saved_client_placements = if save_client_layout {
        remember_clients(&validated, &monitors).unwrap_or_else(|error| {
            tracing::warn!(
                error = %format!("{error:#}"),
                "remembering client display placements after arrange failed"
            );
            0
        })
    } else {
        0
    };
    Ok(json!({
        "status": true,
        "displays": displays,
        "saved_client_placements": saved_client_placements,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_media_policy::topology::{Kind, Mode, Node, Position, ProposedPosition};
    use butterpollo_stream::state::test_support::Fixture;
    use std::time::Instant;

    fn test_node(id: &str, x: i32, y: i32, w: u32, h: u32, primary: bool) -> Node {
        Node {
            id: id.into(),
            label: id.into(),
            kind: Kind::Physical,
            active: true,
            primary,
            desired_position: Position { x, y },
            mode: Mode {
                width: w,
                height: h,
                refresh_hz: 60.0,
            },
            device_id: id.into(),
        }
    }

    #[test]
    fn recovery_journal_guard_releases_earlier_entries_on_partial_error() {
        let released = std::cell::RefCell::new(Vec::<String>::new());
        let outcome: anyhow::Result<()> = (|| {
            let mut guard = RecoveryJournalGuard::new(|id: &str| {
                released.borrow_mut().push(id.to_owned());
            });
            guard.record("mon1".into());
            guard.record("mon2".into());
            anyhow::bail!("simulated disk write failure on mon3");
        })();
        assert!(outcome.is_err());
        assert_eq!(
            *released.borrow(),
            vec!["mon1".to_owned(), "mon2".to_owned()]
        );
    }

    #[test]
    fn arrange_displays_validates_applies_and_respects_launch_and_settle_guards() {
        let f = Fixture::new();
        let current = vec![
            test_node("mon1", 0, 0, 2560, 1440, true),
            test_node("mon2", 2560, 0, 1920, 1080, false),
        ];
        let valid_proposed = vec![
            ProposedPosition {
                device_id: "mon1".into(),
                x: 0,
                y: 0,
                primary: Some(true),
                clone_of: None,
            },
            ProposedPosition {
                device_id: "mon2".into(),
                x: -1920,
                y: 180,
                primary: Some(false),
                clone_of: None,
            },
        ];

        // Refused while a launch holds the transition lock.
        let gate = f.host.launch_transition.lock().unwrap();
        let err = arrange_displays_with(
            &f.host,
            &valid_proposed,
            true,
            || Ok(current.clone()),
            |_| Ok((json!([]), ())),
            |_, _| Ok(0),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("already in progress"));
        drop(gate);

        // Refused while displays are settling after a stream.
        butterpollo_stream::display_session::DISPLAYS_SETTLING.with(|s| s.set(true));
        let err = arrange_displays_with(
            &f.host,
            &valid_proposed,
            true,
            || Ok(current.clone()),
            |_| Ok((json!([]), ())),
            |_, _| Ok(0),
        )
        .unwrap_err();
        butterpollo_stream::display_session::DISPLAYS_SETTLING.with(|s| s.set(false));
        assert!(format!("{err:#}").contains("still going back"));

        // Overlapping layout never reaches apply_positions.
        let applied = std::cell::Cell::new(false);
        let overlap = vec![
            ProposedPosition {
                device_id: "mon1".into(),
                x: 0,
                y: 0,
                primary: Some(true),
                clone_of: None,
            },
            ProposedPosition {
                device_id: "mon2".into(),
                x: 1000,
                y: 0,
                primary: Some(false),
                clone_of: None,
            },
        ];
        assert!(
            arrange_displays_with(
                &f.host,
                &overlap,
                true,
                || Ok(current.clone()),
                |_| {
                    applied.set(true);
                    Ok((json!([]), ()))
                },
                |_, _| Ok(0),
            )
            .is_err()
        );
        assert!(!applied.get());

        // Valid layout invokes apply_positions and passes the queried monitors to remember_clients.
        let remembered = std::cell::Cell::new(false);
        let reply = arrange_displays_with(
            &f.host,
            &valid_proposed,
            true,
            || Ok(current.clone()),
            |nodes| {
                applied.set(true);
                assert_eq!(nodes.len(), 2);
                Ok((
                    json!([{"device_id": "mon1", "x": 0, "y": 0}]),
                    "mon-snapshot",
                ))
            },
            |_, monitors| {
                assert_eq!(*monitors, "mon-snapshot");
                remembered.set(true);
                Ok(1)
            },
        )
        .unwrap();
        assert!(applied.get());
        assert!(remembered.get());
        assert_eq!(reply["status"], true);
        assert_eq!(reply["saved_client_placements"], 1);
    }

    #[test]
    fn arrange_accepts_a_kept_clone_group() {
        let f = Fixture::new();
        // mon1 and its clone share today's rectangle; mon2 sits beside them.
        let current = vec![
            test_node("mon1", 0, 0, 1920, 1080, true),
            test_node("montwin", 0, 0, 1920, 1080, false),
            test_node("mon2", 1920, 0, 1920, 1080, false),
        ];
        let proposed = vec![
            ProposedPosition {
                device_id: "mon1".into(),
                x: 0,
                y: 0,
                primary: Some(true),
                clone_of: None,
            },
            ProposedPosition {
                device_id: "montwin".into(),
                x: 0,
                y: 0,
                primary: Some(false),
                clone_of: Some("mon1".into()),
            },
            ProposedPosition {
                device_id: "mon2".into(),
                x: 1920,
                y: 0,
                primary: Some(false),
                clone_of: None,
            },
        ];
        let applied = std::cell::Cell::new(false);
        let reply = arrange_displays_with(
            &f.host,
            &proposed,
            false,
            || Ok(current.clone()),
            |_| {
                applied.set(true);
                Ok((json!([]), ()))
            },
            |_, _| Ok(0),
        )
        .unwrap();
        assert!(
            applied.get(),
            "a kept clone group must reach apply_positions"
        );
        assert_eq!(reply["status"], true);
    }

    #[test]
    fn display_persistence_resets_only_while_no_stream_starts_or_ends() {
        let f = Fixture::new();
        let resets = std::cell::Cell::new(0);
        let reset = || {
            resets.set(resets.get() + 1);
            Ok(())
        };
        // A launch holds the gate while its display is prepared.
        let launching = f.host.launch_transition.lock().unwrap();
        assert!(reset_persistence(&f.host, reset).is_err());
        drop(launching);
        f.host
            .sessions
            .lock()
            .unwrap()
            .teardown
            .insert("x".into(), Instant::now());
        assert!(reset_persistence(&f.host, reset).is_err());
        f.host.sessions.lock().unwrap().teardown.clear();
        f.host.monitors.lock().unwrap().insert(
            "x".into(),
            std::sync::Arc::new(butterpollo_win_display::display::Retained::inert("x")),
        );
        assert!(reset_persistence(&f.host, reset).is_err());
        f.host.monitors.lock().unwrap().clear();
        // A stream's end still at work on the displays, its teardown long over.
        butterpollo_stream::display_session::DISPLAYS_SETTLING.with(|settling| settling.set(true));
        let settling = reset_persistence(&f.host, reset);
        butterpollo_stream::display_session::DISPLAYS_SETTLING.with(|settling| settling.set(false));
        assert!(format!("{:#}", settling.unwrap_err()).contains("still going back"));
        // Not holding the launch gate past its answer.
        assert!(f.host.launch_transition.try_lock().is_ok());
        assert_eq!(resets.get(), 0);
        assert_eq!(reset_persistence(&f.host, reset).unwrap()["status"], true);
        assert_eq!(resets.get(), 1);
        // The launch gate is free again afterwards.
        assert!(f.host.launch_transition.try_lock().is_ok());
    }
}
