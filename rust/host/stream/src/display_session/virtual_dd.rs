//! Virtual display resolution, shared/joined identity selection, and display
//! arrangement acquisition and verification during stream preparation.
use super::policy::{
    REMEMBERED_RESOLUTION, asked_game_display, browser_keeps_monitors, is_second_screen,
    second_monitor, virtual_display_identity, virtual_display_layout, virtual_display_mode,
};
use crate::state::{Launch, Shared};
use anyhow::Result;
use butterpollo_config::config::Config;
use butterpollo_media_policy::display_policy::{Arrangement, HostDisplay};
use butterpollo_session::session::Role;
use butterpollo_win_display::{display, display_arrangement};

/// Resolved virtual-display availability and target physical output for a launch.
pub(super) struct VirtualSelection<'a> {
    pub(super) mode: &'a str,
    pub(super) client_virtual: Option<bool>,
    pub(super) virtual_mode: bool,
    pub(super) headless_fallback: bool,
    pub(super) output: String,
}

/// Effective physical/virtual display output override from guest-room, app, or client settings.
pub(super) fn display_output_override<'a>(
    launch: &'a Launch,
    app: Option<&'a butterpollo_session::state::App>,
) -> Option<&'a str> {
    launch
        .guest_room_output()
        .or_else(|| {
            app.and_then(|a| a.extra.get("display-output"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| {
            launch
                .client
                .extra
                .get("output_name_override")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
        })
}

/// Pure virtual-display request inputs shared by fresh preparation and retained-lease checks.
pub(super) fn virtual_display_request<'a>(
    launch: &Launch,
    app: Option<&butterpollo_session::state::App>,
    config: &'a Config,
    client_display: Option<HostDisplay>,
    background: bool,
    mode: &str,
    output_override: Option<&'a str>,
) -> butterpollo_media_policy::display_policy::VirtualDisplayRequest<'a> {
    let client_virtual = launch
        .options
        .get("virtualDisplay")
        .map(|value| value != "0");
    butterpollo_media_policy::display_policy::VirtualDisplayRequest {
        client_requested: client_virtual == Some(true)
            || matches!(client_display, Some(HostDisplay::Virtual(_))),
        // Streaming the PC's own monitor would show the device whatever
        // the person at the PC is doing.
        client_physical: client_display == Some(HostDisplay::Physical) && !background,
        client_forced: background
            || launch
                .client
                .extra
                .get("always_use_virtual_display")
                .is_some_and(|v| v == true || v == "true"),
        app_requested: app.is_some_and(|a| {
            crate::process::app_bool(a, "virtual-display", false)
                // Apollo's earlier name, which loading the library also
                // moves (`migrate_app`).
                || crate::process::app_bool(a, "virtual-screen", false)
        }),
        configured: mode != "disabled" || config.boolean("dd_activate_virtual_display", false),
        output_override,
        configured_output: config.get("output_name", ""),
        headless: false,
    }
}

/// Decide whether this launch uses a virtual display, warn when fallback occurs,
/// and resolve a second screen's alternate physical monitor when streaming physically.
#[allow(clippy::too_many_arguments)]
pub(super) fn select_virtual_mode<'a>(
    launch: &'a Launch,
    app: Option<&'a butterpollo_session::state::App>,
    config: &'a Config,
    client_display: Option<HostDisplay>,
    background: bool,
    output_override: Option<&'a str>,
    output: &str,
    physical_only: bool,
    joining_physical_game: bool,
) -> Result<VirtualSelection<'a>> {
    let mode = virtual_display_mode(config, &launch.client, app, display::virtual_display_os());
    let client_virtual = launch
        .options
        .get("virtualDisplay")
        .map(|value| value != "0");
    if joining_physical_game {
        if launch.is_guest_room() {
            tracing::info!(
                client = %launch.client.name,
                output = %output,
                "opening this PC to browser guests; streaming the physical display without changing its mode or creating a virtual display"
            );
        } else {
            tracing::info!(
                client = %launch.client.name,
                "guest is joining a game running on the physical display; streaming the physical display without creating a virtual display"
            );
        }
        launch.warnings.clear("display_virtual");
        return Ok(VirtualSelection {
            mode,
            client_virtual,
            virtual_mode: false,
            headless_fallback: false,
            output: output.to_owned(),
        });
    }
    let mut display_request = virtual_display_request(
        launch,
        app,
        config,
        client_display,
        background,
        mode,
        output_override,
    );
    if !physical_only && !display_request.requested() {
        display_request.headless =
            butterpollo_win_graphics::capture::displays().is_ok_and(|displays| displays.is_empty());
        if display_request.headless {
            tracing::info!(
                "no display is active; this stream uses a virtual display although the settings or the client turn it off"
            );
        }
    }
    let virtual_mode =
        display_request.uses_virtual(physical_only, display::ensure_virtual_display_available);
    // A device's second screen shows another monitor than its first one, which
    // would otherwise show both screens the same picture.
    let second_screen_monitor =
        (!virtual_mode && launch.role == Role::Stream && is_second_screen(&launch.client.uuid))
            .then(|| second_monitor(output))
            .flatten();
    if !virtual_mode && launch.role == Role::Stream && is_second_screen(&launch.client.uuid) {
        match &second_screen_monitor {
            Some(monitor) => {
                tracing::info!(monitor = %monitor, first = %output, "the second screen streams another monitor");
                launch.warnings.clear("display_second_screen");
            }
            None => launch.warnings.set(
                "display_second_screen",
                "This PC streams its own monitor and has no other one, so the second screen shows the same picture as the first. Turn on the virtual display, or connect a second monitor, for a second picture.",
            ),
        }
    }
    let resolved_output = second_screen_monitor.unwrap_or_else(|| output.to_owned());
    if background && !virtual_mode && launch.role == Role::Stream {
        anyhow::bail!(
            "background streaming needs Rubylight's virtual display, which is unavailable{}; it never streams the PC's own monitor",
            if physical_only {
                " while Windows is locked"
            } else {
                ""
            }
        );
    }
    if physical_only && display_request.requested() {
        launch.warnings.set("display_virtual", "Windows was locked and the virtual display could not be set up there, so this stream shows the physical display. Start the stream again after signing in to use the virtual display.");
    } else if display_request.requested()
        && !virtual_mode
        && let Some(reason) = butterpollo_media_policy::os_gate::missing(
            display::windows_build(),
            butterpollo_media_policy::os_gate::Feature::VirtualDisplay,
        )
    {
        launch.warnings.set("display_virtual", format!("Using the physical display because this Windows cannot load the virtual display driver. {reason} Update to Windows 11 23H2 or later to use a virtual display."));
    } else if display_request.requested() && !virtual_mode {
        launch.warnings.set("display_virtual", "Using a physical display because the virtual display driver is unavailable. The desktop is visible locally and its refresh can limit fresh frames; repair the virtual display driver (run \"butterpollo-setup.exe --repair-drivers --now\" from the Rubylight folder in an administrator shell) or explicitly select the physical display.");
    } else {
        launch.warnings.clear("display_virtual");
    }
    Ok(VirtualSelection {
        mode,
        client_virtual,
        virtual_mode,
        headless_fallback: display_request.headless && virtual_mode,
        output: resolved_output,
    })
}

/// Resolved virtual display identity and whether this stream shares or joins an
/// existing display.
pub(super) struct VirtualIdentity {
    pub(super) shared_id: String,
    pub(super) joined_mode: Option<(u32, u32, u32)>,
    pub(super) shares: bool,
}

/// Resolve the stable virtual display identity, creating a shared GUID if needed,
/// and check whether a joinable running game display should be joined.
pub(super) fn resolve_virtual_identity(
    h: &Shared,
    launch: &Launch,
    app: Option<&butterpollo_session::state::App>,
    config: &Config,
    virtual_mode: bool,
    mode: &str,
) -> Result<VirtualIdentity> {
    let id = virtual_display_identity(config, launch, app);
    let shared_id = if mode == "shared" {
        let mut paired = h.paired.write().unwrap();
        let existing = paired.document["root"]["shared_virtual_display_guid"]
            .as_str()
            .filter(|value| uuid::Uuid::parse_str(value).is_ok())
            .map(str::to_owned);
        if let Some(id) = existing {
            id
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            paired.document["root"]["shared_virtual_display_guid"] = id.clone().into();
            paired.save(&h.paired_path)?;
            id
        }
    } else {
        id
    };
    // Stream here too: the game is on the display it is on. A display of its
    // own would show this device an empty desktop.
    let joined_id = asked_game_display(h, launch, app, virtual_mode, mode, &shared_id);
    // Gone with its last stream: this stream makes its own, as usual.
    let joined = joined_id.and_then(|id| display::joinable_mode(&id).map(|mode| (id, mode)));
    let joined_mode = joined.as_ref().map(|(_, mode)| *mode);
    let shares = mode == "shared" || joined.is_some();
    let shared_id = joined.map_or(shared_id, |(id, _)| id);
    Ok(VirtualIdentity {
        shared_id,
        joined_mode,
        shares,
    })
}

/// Whether this stream remembers a resolution/scale chosen in Windows and any
/// previously saved resolution.
pub(super) fn remembered_resolution(
    launch: &Launch,
    virtual_mode: bool,
    shares: bool,
    has_device_mode: bool,
) -> (bool, Option<(u32, u32)>) {
    let remember = launch.role == Role::Stream
        && virtual_mode
        && !shares
        && !has_device_mode
        && launch
            .client
            .extra
            .get("remember_display_mode")
            .is_some_and(|v| v == true || v == "true");
    let resolution = if remember {
        launch
            .client
            .extra
            .get(REMEMBERED_RESOLUTION)
            .and_then(serde_json::Value::as_str)
            .and_then(butterpollo_media_policy::display_policy::parse_resolution)
    } else {
        None
    };
    (remember, resolution)
}

/// Acquired display arrangement and verification results for a prepared launch.
pub(super) struct LayoutResult<'a> {
    pub(super) configured: &'a str,
    pub(super) selection: &'a str,
    pub(super) monitors_kept: bool,
    pub(super) parsed: Option<Arrangement>,
    pub(super) arrangement: Option<display_arrangement::Lease>,
    /// Whether the device may learn the layout the stream ends with. A stream on
    /// a host with nothing on before it is alone because there was nothing else,
    /// not because the user chose it (issue #193).
    pub(super) learnable: bool,
    pub(super) start_primary_mismatch: bool,
}

/// Compute the pre-stream display nodes used to distinguish a headless host
/// (no other displays active before the stream) from one where Windows switched
/// the user's displays off (issue #193).
///
/// For `Role::Stream` virtual displays, `original` is captured before the virtual
/// display is created. For `Role::RemoteMonitor` (where `retained.is_some()` and
/// `original` is `None`), `remote_before` is captured before `remote_display::activate`;
/// if the remote monitor was already active (`!created_remote`), its own node is
/// excluded so a headless host reconnecting to its retained monitor still sees no
/// other active displays.
pub(super) fn before_stream_nodes(
    original: Option<&display::Snapshot>,
    remote_before: Option<&display::Snapshot>,
    created_remote: bool,
    output: &str,
) -> Option<Vec<butterpollo_media_policy::topology::Node>> {
    if let Some(snapshot) = original {
        return Some(snapshot.nodes.clone());
    }
    let snapshot = remote_before?;
    if created_remote {
        return Some(snapshot.nodes.clone());
    }
    let target_id = display::monitors().ok().and_then(|monitors| {
        monitors
            .into_iter()
            .find(|m| m.matches(output))
            .map(|m| m.device_id)
    });
    Some(exclude_device(&snapshot.nodes, target_id.as_deref()))
}

fn exclude_device(
    nodes: &[butterpollo_media_policy::topology::Node],
    device_id: Option<&str>,
) -> Vec<butterpollo_media_policy::topology::Node> {
    match device_id {
        Some(id) => nodes
            .iter()
            .filter(|node| !node.device_id.eq_ignore_ascii_case(id))
            .cloned()
            .collect(),
        None => nodes.to_vec(),
    }
}

/// Whether a virtual display launch will acquire `Arrangement::Exclusive`
/// immediately after creation, making `hotplug::Protection::settle()`'s 500 ms
/// quiet-period wait redundant because `Lease::acquire` disables all physical
/// monitors right afterward.
pub(super) fn planned_exclusive_layout(
    launch: &Launch,
    app: Option<&butterpollo_session::state::App>,
    config: &Config,
    client_display: Option<HostDisplay>,
) -> bool {
    if launch.role != Role::Stream {
        return false;
    }
    let configured = virtual_display_layout(config, &launch.client, app, client_display);
    if browser_keeps_monitors(launch, configured, true)
        || matches!(configured, "disabled" | "verify_only")
    {
        return false;
    }
    Arrangement::parse(configured)
        .ok()
        .unwrap_or(Arrangement::Exclusive)
        == Arrangement::Exclusive
}

/// Whether a virtual display launch may skip `hotplug::Protection::settle()`'s
/// 500 ms quiet-period wait (while still running one immediate protection pass).
/// Joined streams and launches arriving while another stream or remote monitor
/// holds a display arrangement lease never skip settle, because `Lease::acquire`
/// joins the active lease (which may keep physical monitors active).
#[allow(clippy::too_many_arguments)]
pub(super) fn should_skip_hotplug_settle(
    virtual_mode: bool,
    has_retained: bool,
    joined_any: bool,
    has_active_lease: bool,
    launch: &Launch,
    app: Option<&butterpollo_session::state::App>,
    config: &Config,
    client_display: Option<HostDisplay>,
) -> bool {
    virtual_mode
        && !has_retained
        && !joined_any
        && !has_active_lease
        && planned_exclusive_layout(launch, app, config, client_display)
}

/// Acquire the display arrangement lease (if any) and verify that
/// Windows took the requested display arrangement.
#[allow(clippy::too_many_arguments)]
pub(super) fn acquire_and_verify_layout<'a>(
    h: &Shared,
    launch: &'a Launch,
    app: Option<&'a butterpollo_session::state::App>,
    config: &'a Config,
    client_display: Option<HostDisplay>,
    virtual_mode: bool,
    virtual_layout: bool,
    output: &str,
    display: Option<&display::Guard>,
    reapply_mode: bool,
    original: Option<display::Snapshot>,
    before_stream: Option<Vec<butterpollo_media_policy::topology::Node>>,
) -> Result<LayoutResult<'a>> {
    // The client's choice for this stream comes before the device, app
    // and host layouts.
    let configured = if virtual_layout {
        virtual_display_layout(
            config,
            &launch.client,
            app,
            client_display.filter(|_| virtual_mode),
        )
    } else {
        config.get("dd_configuration_option", "verify_only")
    };
    let monitors_kept = browser_keeps_monitors(launch, configured, virtual_layout);
    let selection = if monitors_kept {
        Arrangement::Primary.name()
    } else {
        configured
    };
    // An unknown layout falls back to the default: exclusive for a
    // virtual display, verify only (no arrangement) for a physical one.
    // A remote monitor takes which displays stay on and which is primary
    // from it; the remote monitor layout places it.
    let parsed = if !matches!(launch.role, Role::Stream | Role::RemoteMonitor)
        || matches!(selection, "disabled" | "verify_only")
    {
        None
    } else {
        Arrangement::parse(configured)
            .inspect_err(|_| {
                butterpollo_config::config::invalid(
                    if virtual_layout {
                        "virtual_display_layout"
                    } else {
                        "dd_configuration_option"
                    },
                    configured,
                )
            })
            .ok()
            .or(virtual_layout.then_some(Arrangement::Exclusive))
            .map(|parsed| {
                if monitors_kept {
                    Arrangement::Primary
                } else {
                    parsed
                }
            })
            .and_then(|parsed| {
                if launch.role == Role::RemoteMonitor {
                    parsed.for_remote_monitor()
                } else {
                    Some(parsed)
                }
            })
    };
    // The layout from before the stream's display was created (or the other displays
    // before a retained remote monitor reconnected), for telling a host that had no
    // display on (headless, or every monitor off) from one where Windows switched the
    // user's displays off (issue #193).
    let began_alone = before_stream
        .as_deref()
        .is_some_and(|nodes| nodes.iter().all(|node| !node.active));
    let arrangement = match parsed {
        Some(parsed) => {
            let retained = crate::remote_display::outputs(h);
            match display_arrangement::Lease::acquire(
                output,
                parsed,
                &retained,
                virtual_mode && display.is_some(),
                original,
                butterpollo_session::state::device_uuid(&launch.client.uuid),
            ) {
                Ok(lease) => Some(lease),
                // The remote monitor still works where the remote monitor
                // layout put it.
                Err(error) if launch.role == Role::RemoteMonitor => {
                    tracing::warn!(error = %format!("{error:#}"), layout = selection, "remote monitor layout could not be applied");
                    launch.warnings.set("display_layout", format!("The virtual display layout ({selection}) could not be applied to this remote monitor ({error:#}), so the other displays stay as they are. Check Windows display settings and reconnect."));
                    None
                }
                Err(error) => return Err(error),
            }
        }
        _ => None,
    };
    if let Some(display) = display.filter(|_| reapply_mode) {
        // Applying the layout can recall the display's saved mode.
        display.apply_virtual_mode("after layout");
    }
    let in_force = arrangement
        .as_ref()
        .map(display_arrangement::Lease::arrangement);
    let expected = in_force.map_or(selection, |arrangement| arrangement.name());
    // A monitor still on its way back leaves the stream's display alone for now, which
    // says nothing of the layout.
    let mut start_primary_mismatch = false;
    let layout_took = if !virtual_layout
        || arrangement
            .as_ref()
            .is_none_or(display_arrangement::Lease::after_cut_watch)
    {
        true
    } else {
        match display::monitors() {
            Ok(monitors) => {
                let active: Vec<_> = monitors
                    .into_iter()
                    .map(|m| (m.display_name, m.primary))
                    .collect();
                match butterpollo_media_policy::display_policy::layout_mismatch(
                    expected,
                    output,
                    &active,
                    before_stream.as_deref(),
                ) {
                    None => true,
                    Some(actual) => {
                        // Only the primary is the watch's to put back; the card drops
                        // the warning once it did.
                        start_primary_mismatch =
                            expected == "extended_primary" && actual == "extended";
                        tracing::warn!(
                            output = %output,
                            planned = expected,
                            actual,
                            "Windows did not apply the virtual display layout"
                        );
                        launch.warnings.set(
                            "display_layout",
                            format!("Windows did not apply the {expected} display layout; the stream's display is {actual}. Check that no other display tool rearranges displays, then reconnect."),
                        );
                        false
                    }
                }
            }
            // A layout Windows would not report is not one it took.
            Err(_) => false,
        }
    };
    Ok(LayoutResult {
        configured,
        selection,
        monitors_kept,
        parsed,
        arrangement,
        learnable: layout_took && !began_alone,
        start_primary_mismatch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_media_policy::display_policy::layout_mismatch;
    use butterpollo_media_policy::topology::{Kind, Mode, Node, Position};

    fn node(device_id: &str, active: bool) -> Node {
        Node {
            id: device_id.into(),
            device_id: device_id.into(),
            label: device_id.into(),
            kind: Kind::Physical,
            active,
            primary: active,
            mode: Mode {
                width: 1920,
                height: 1080,
                refresh_hz: 60.0,
            },
            desired_position: Position { x: 0, y: 0 },
        }
    }

    #[test]
    fn headless_remote_monitor_reconnect_does_not_report_layout_mismatch() {
        // Reconnecting to an already-active retained remote monitor on a headless host:
        // excluding the remote monitor itself leaves no other active displays.
        let before = exclude_device(&[node("remote-1", true)], Some("remote-1"));
        let active = vec![(r"\\.\DISPLAY2".to_string(), true)];
        assert_eq!(
            layout_mismatch("extended", r"\\.\DISPLAY2", &active, Some(&before)),
            None
        );

        // With a physical display active before reconnect, Windows switching it off
        // is still detected as a mismatch.
        let with_physical = exclude_device(
            &[node("phys-1", true), node("remote-1", true)],
            Some("remote-1"),
        );
        assert_eq!(
            layout_mismatch("extended", r"\\.\DISPLAY2", &active, Some(&with_physical)),
            Some("exclusive")
        );
    }

    #[test]
    fn planned_exclusive_layout_gates_skip_hotplug_settle() {
        let fixture = crate::state::test_support::Fixture::new();
        let client = fixture.client(u32::MAX);
        let config = Config::default();
        let stream_launch = fixture.launch(client.clone(), Role::Stream);

        // Standalone exclusive virtual stream skips the 500 ms quiet-period wait.
        assert!(planned_exclusive_layout(
            &stream_launch,
            None,
            &config,
            None
        ));
        assert!(should_skip_hotplug_settle(
            true,
            false,
            false,
            false,
            &stream_launch,
            None,
            &config,
            None,
        ));

        // Multi-stream joins or any active arrangement lease (e.g. non-exclusive stream
        // or Remote Monitor) must NEVER skip hotplug settle.
        assert!(!should_skip_hotplug_settle(
            true,
            false,
            true,
            false,
            &stream_launch,
            None,
            &config,
            None,
        ));
        assert!(!should_skip_hotplug_settle(
            true,
            false,
            false,
            true,
            &stream_launch,
            None,
            &config,
            None,
        ));
        assert!(!should_skip_hotplug_settle(
            false,
            false,
            false,
            false,
            &stream_launch,
            None,
            &config,
            None,
        ));
        assert!(!should_skip_hotplug_settle(
            true,
            true,
            false,
            false,
            &stream_launch,
            None,
            &config,
            None,
        ));

        // Remote Monitor role or non-exclusive layouts never qualify.
        let remote_launch = fixture.launch(client, Role::RemoteMonitor);
        assert!(!planned_exclusive_layout(
            &remote_launch,
            None,
            &config,
            None
        ));
        for layout in ["extended", "extended_primary", "disabled", "verify_only"] {
            let cfg = Config::parse(&format!("virtual_display_layout={layout}")).unwrap();
            assert!(
                !planned_exclusive_layout(&stream_launch, None, &cfg, None),
                "{layout} must not qualify for skip_hotplug_settle"
            );
        }
    }
}
