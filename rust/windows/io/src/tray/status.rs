//! What state the host is in and how the tray shows it: the status, its 7.0
//! badge colour (mirroring `rust/web/src/styles/tokens.css`), the badge
//! composited onto the brand icon as pure RGBA, the menu's header line and the
//! status-first menu. Win32 stays in `tray.rs` and `tray/icon.rs`.
use super::Action;
use butterpollo_session::tray::Icon;

/// `--brand`, the ruby of the Rubylight mark.
pub const BRAND: [u8; 3] = [0xc4, 0x12, 0x42];
/// `--media-ok`.
pub const MEDIA_OK: [u8; 3] = [0x45, 0xe0, 0xa0];
/// `--media-warn`.
pub const MEDIA_WARN: [u8; 3] = [0xf5, 0xb0, 0x41];
/// `--media-danger`.
pub const MEDIA_DANGER: [u8; 3] = [0xff, 0x70, 0x70];
/// The badge's outer hairline: reads on dark taskbars.
pub const RING_LIGHT: [u8; 3] = [0xff, 0xff, 0xff];
/// The badge's inner ring: reads on light taskbars and gives the fill a crisp edge.
pub const RING_DARK: [u8; 3] = [0x0b, 0x0d, 0x12];

/// What the host is doing, as the tray shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing runs: the plain brand icon.
    Idle,
    /// An app runs and a client streams it.
    Streaming,
    /// The app runs without a client (paused).
    Attention,
    /// The app closed right after it started.
    Error,
}

impl Status {
    pub const ALL: [Status; 4] = [
        Status::Idle,
        Status::Streaming,
        Status::Attention,
        Status::Error,
    ];

    /// The tray's status from the running app's icon state, and whether that
    /// app's launch failed.
    pub fn from_icon(icon: Icon, launch_failed: bool) -> Self {
        match icon {
            Icon::Idle => Status::Idle,
            _ if launch_failed => Status::Error,
            Icon::Streaming => Status::Streaming,
            Icon::Paused => Status::Attention,
        }
    }

    /// The status's 7.0 colour.
    pub fn color(self) -> [u8; 3] {
        match self {
            Status::Idle => BRAND,
            Status::Streaming => MEDIA_OK,
            Status::Attention => MEDIA_WARN,
            Status::Error => MEDIA_DANGER,
        }
    }

    /// Position in [`Status::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// Whether the icon carries a badge: Idle keeps the plain brand icon, as before 7.0.
    pub fn badged(self) -> bool {
        self != Status::Idle
    }
}

/// The badge's circle in a `size` px icon: diameter, outer hairline and dark ring widths.
/// About 48% of the icon, at least 8 px so the colour still reads at 16 px, and a whole
/// number of pixels so its centre sits on the pixel grid.
pub fn badge_geometry(size: usize) -> (f32, f32, f32) {
    let diameter = ((size as f32 * 0.48).round()).max(8.0).min(size as f32);
    let light = (size as f32 / 32.0).max(0.70);
    let dark = (size as f32 / 22.0).max(0.85);
    (diameter, light, dark)
}

/// Exact Euclidean signed distance to a convex polygon (negative inside).
fn polygon_sdf(px: f32, py: f32, points: &[[f32; 2]]) -> f32 {
    let mut nearest = f32::MAX;
    let mut positive = false;
    let mut negative = false;
    let count = points.len();
    for i in 0..count {
        let a = points[i];
        let b = points[(i + 1) % count];
        let (vx, vy) = (b[0] - a[0], b[1] - a[1]);
        let len_sq = (vx * vx + vy * vy).max(f32::EPSILON);
        let t = (((px - a[0]) * vx + (py - a[1]) * vy) / len_sq).clamp(0.0, 1.0);
        let dist = (px - (a[0] + t * vx)).hypot(py - (a[1] + t * vy));
        if dist < nearest {
            nearest = dist;
        }
        let cross = (px - b[0]) * (a[1] - b[1]) - (a[0] - b[0]) * (py - b[1]);
        if cross > 0.0 {
            positive = true;
        } else if cross < 0.0 {
            negative = true;
        }
    }
    if !(positive && negative) {
        -nearest
    } else {
        nearest
    }
}

/// Draw the status's badge in the bottom-right corner of a `width`×`height`
/// icon image: BGRA rows with straight alpha. False, leaving the image as is,
/// for Idle or an image without alpha (it then shows as is).
pub fn composite(pixels: &mut [u8], width: usize, height: usize, status: Status) -> bool {
    if !status.badged()
        || width == 0
        || height == 0
        || pixels.len() < width * height * 4
        || !pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
    {
        return false;
    }
    let size = width.min(height);
    let (diameter, base_light, base_dark) = badge_geometry(size);
    // Keep ring widths crisp for circles while slightly tightening polygon rings
    // so the triangle and diamond preserve a vivid pure colour core even at 16 px.
    let (light, dark) = match status {
        Status::Attention => (
            (size as f32 / 38.0).max(0.55),
            (size as f32 / 28.0).max(0.65),
        ),
        Status::Error => (
            (size as f32 / 34.0).max(0.65),
            (size as f32 / 24.0).max(0.80),
        ),
        _ => (base_light, base_dark),
    };
    let radius = diameter / 2.0;
    let (cx, cy) = (width as f32 - radius, height as f32 - radius);
    let fill = status.color();
    let triangle = [
        [cx, cy - radius],
        [cx - radius, cy + radius * 0.92],
        [cx + radius, cy + radius * 0.92],
    ];
    let diamond = [
        [cx, cy - radius],
        [cx + radius, cy],
        [cx, cy + radius],
        [cx - radius, cy],
    ];
    // The badge's shape differs per status, so colour is not the only
    // signal: Streaming a circle, Attention a triangle, Error a diamond.
    // All shapes fit strictly within `[width - diameter, width)` ×
    // `[height - diameter, height)` so no vertex ever clips off the canvas.
    let signed = |px: f32, py: f32| -> f32 {
        match status {
            Status::Streaming => (px - cx).hypot(py - cy) - radius,
            Status::Error => polygon_sdf(px, py, &diamond),
            _ => polygon_sdf(px, py, &triangle),
        }
    };
    // Fraction of the pixel at signed distance `s` from the edge: a
    // one-pixel ramp. `offset` walks in from the edge for each ring band.
    let within = |offset: f32, s: f32| (0.5 - (s + offset)).clamp(0.0, 1.0);
    for y in 0..height {
        for x in 0..width {
            let s = signed(x as f32 + 0.5, y as f32 + 0.5);
            let coverage = within(0.0, s);
            if coverage == 0.0 {
                continue;
            }
            let in_dark = within(light, s);
            let in_fill = within(light + dark, s);
            let mut color = [0f32; 3];
            for (c, value) in color.iter_mut().enumerate() {
                *value = f32::from(RING_LIGHT[c]) * (1.0 - in_dark)
                    + f32::from(RING_DARK[c]) * (in_dark - in_fill)
                    + f32::from(fill[c]) * in_fill;
            }
            let pixel = &mut pixels[(y * width + x) * 4..][..4];
            let below = f32::from(pixel[3]) / 255.0 * (1.0 - coverage);
            let alpha = coverage + below;
            // BGRA: the colour is RGB.
            for (c, rgb) in [2usize, 1, 0].into_iter().enumerate() {
                pixel[c] =
                    ((color[rgb] * coverage + f32::from(pixel[c]) * below) / alpha).round() as u8;
            }
            pixel[3] = (alpha * 255.0).round() as u8;
        }
    }
    true
}

/// Shortcut hint shown on the tray's Disconnect Work entry when the global hotkey is active.
pub const WORK_DISCONNECT_SHORTCUT: &str = "Ctrl+Alt+Shift+End";

/// Compact Workstation Mode status displayed in the tray icon, tooltip and menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkStatus {
    pub controller: bool,
    pub viewers: usize,
    pub pending: bool,
    pub stopping: bool,
    pub approval_required: bool,
    pub shortcut: bool,
}

impl WorkStatus {
    /// Whether Workstation Mode has an active connection, pending request, or disconnect in progress.
    pub const fn is_active(self) -> bool {
        self.controller || self.viewers > 0 || self.pending || self.stopping
    }

    /// Whether the local Disconnect Work action can cut off an active or pending connection.
    pub const fn can_disconnect(self) -> bool {
        !self.stopping && (self.controller || self.viewers > 0 || self.pending)
    }
}

/// The tray icon badge status combining gaming state with optional Workstation Mode activity.
/// Shows the existing streaming badge while Work is active without masking gaming paused or error state.
pub const fn badge_status(status: Status, work: Option<WorkStatus>) -> Status {
    match status {
        Status::Idle => match work {
            Some(work) if work.is_active() => Status::Streaming,
            _ => Status::Idle,
        },
        other => other,
    }
}

/// Compact, truthful Workstation Mode status line without device names or user data.
pub fn work_header(work: WorkStatus) -> String {
    let mut parts = Vec::new();
    if work.controller {
        parts.push("controller".to_owned());
    }
    match work.viewers {
        0 => {}
        1 => parts.push("1 viewer".to_owned()),
        count => parts.push(format!("{count} viewers")),
    }
    if work.stopping {
        parts.push("disconnecting".to_owned());
    } else if work.pending {
        parts.push("request pending".to_owned());
    }
    if parts.is_empty() {
        parts.push("no remote access".to_owned());
    }
    if work.approval_required {
        parts.push("further approval at PC".to_owned());
    }
    format!("Work: {}", parts.join(", "))
}

fn disconnect_work_label(work: WorkStatus) -> String {
    if work.shortcut {
        format!("Disconnect Work\t{WORK_DISCONNECT_SHORTCUT}")
    } else {
        "Disconnect Work".to_owned()
    }
}

/// The menu's first, disabled line: what is happening.
pub fn header(status: Status, app: Option<&str>) -> String {
    match (status, app) {
        (Status::Streaming, Some(app)) => format!("Streaming {app}"),
        (Status::Streaming, None) => "Streaming Desktop".to_owned(),
        (Status::Attention, Some(app)) => format!("Needs attention: {app} is paused"),
        (Status::Attention, None) => "Needs attention: stream is paused".to_owned(),
        (Status::Error, Some(app)) => {
            format!("Needs attention: {app} closed right after it started")
        }
        (Status::Error, None) => "Needs attention: launch failed".to_owned(),
        (Status::Idle, _) => "Ready".to_owned(),
    }
}

/// Minimum bitrate offered by the tray quick-control menu (2 Mbps).
pub const MIN_BITRATE_KBPS: u32 = 2_000;

/// Preset steps (in kbps) offered in the tray's live bitrate submenu, filtered by the stream's cap.
pub const BITRATE_PRESETS_KBPS: &[u32] = &[
    5_000, 10_000, 20_000, 35_000, 50_000, 75_000, 100_000, 150_000, 200_000, 300_000, 500_000,
];

/// Tolerance (in kbps) when matching the live stream bitrate to a preset checkmark.
const ACTIVE_PRESET_TOLERANCE_KBPS: u32 = 250;

/// Live stream bitrate snapshot shown in the tray menu while a stream is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveBitrate {
    pub current_kbps: u32,
    pub ceiling_kbps: u32,
}

/// Format a bitrate in kbps for concise tray menu labels ("500 kbps", "2.5 Mbps", "50 Mbps").
pub fn format_bitrate(kbps: u32) -> String {
    if kbps < 1_000 {
        return format!("{kbps} kbps");
    }
    let mbps = kbps / 1_000;
    let tenths = (kbps % 1_000) / 100;
    if tenths == 0 {
        format!("{mbps} Mbps")
    } else {
        format!("{mbps}.{tenths} Mbps")
    }
}

/// Clamp `kbps` to the tray control bounds `[min_floor, ceiling]`.
pub fn clamp_bitrate_kbps(kbps: u32, ceiling_kbps: u32) -> u32 {
    let ceiling = ceiling_kbps.max(1);
    let floor = MIN_BITRATE_KBPS.min(ceiling);
    kbps.clamp(floor, ceiling)
}

/// Apply a signed quick-adjust delta (in kbps) to `current_kbps`, clamped to valid bounds.
pub fn adjust_bitrate_kbps(current_kbps: u32, delta_kbps: i32, ceiling_kbps: u32) -> u32 {
    let next = if delta_kbps >= 0 {
        current_kbps.saturating_add(delta_kbps as u32)
    } else {
        current_kbps.saturating_sub(delta_kbps.unsigned_abs())
    };
    clamp_bitrate_kbps(next, ceiling_kbps)
}

/// Preset bitrates available up to `ceiling_kbps` (ascending, deduplicated).
pub fn bitrate_presets(ceiling_kbps: u32) -> Vec<u32> {
    let ceiling = ceiling_kbps.max(1);
    let mut list: Vec<u32> = BITRATE_PRESETS_KBPS
        .iter()
        .copied()
        .filter(|&kbps| kbps <= ceiling)
        .collect();
    if (ceiling >= MIN_BITRATE_KBPS && list.last().copied() != Some(ceiling)) || list.is_empty() {
        list.push(ceiling);
    }
    list
}

/// Whether `current_kbps` matches `preset_kbps` closely enough to display the active checkmark.
pub fn is_active_bitrate(current_kbps: u32, preset_kbps: u32) -> bool {
    current_kbps.abs_diff(preset_kbps) <= ACTIVE_PRESET_TOLERANCE_KBPS
}

/// A line of the tray's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// What is happening; never clickable.
    Header(String),
    Separator,
    Entry {
        action: Action,
        label: String,
        enabled: bool,
        checked: bool,
    },
    /// Nested popup submenu (such as live bitrate quick control during active streaming).
    Submenu {
        label: String,
        items: Vec<Item>,
    },
}

fn entry(action: Action, label: impl Into<String>) -> Item {
    Item::Entry {
        action,
        label: label.into(),
        enabled: true,
        checked: false,
    }
}

/// Build the live stream bitrate quick-adjust + preset submenu.
pub fn bitrate_submenu(live: LiveBitrate) -> Item {
    let ceiling = live.ceiling_kbps.max(1);
    let floor = MIN_BITRATE_KBPS.min(ceiling);
    let presets = bitrate_presets(ceiling);
    let matched_preset = presets
        .iter()
        .any(|&p| is_active_bitrate(live.current_kbps, p));

    let mut sub = Vec::new();
    if !matched_preset {
        sub.push(Item::Header(format!(
            "Current: {}",
            format_bitrate(live.current_kbps)
        )));
        sub.push(Item::Separator);
    }
    sub.extend([
        Item::Entry {
            action: Action::AdjustBitrateKbps(10_000),
            label: "+10 Mbps".to_owned(),
            enabled: live.current_kbps < ceiling,
            checked: false,
        },
        Item::Entry {
            action: Action::AdjustBitrateKbps(5_000),
            label: "+5 Mbps".to_owned(),
            enabled: live.current_kbps < ceiling,
            checked: false,
        },
        Item::Entry {
            action: Action::AdjustBitrateKbps(-5_000),
            label: "-5 Mbps".to_owned(),
            enabled: live.current_kbps > floor,
            checked: false,
        },
        Item::Entry {
            action: Action::AdjustBitrateKbps(-10_000),
            label: "-10 Mbps".to_owned(),
            enabled: live.current_kbps > floor,
            checked: false,
        },
        Item::Separator,
    ]);
    for preset in presets {
        sub.push(Item::Entry {
            action: Action::SetBitrateKbps(preset),
            label: format_bitrate(preset),
            enabled: true,
            checked: is_active_bitrate(live.current_kbps, preset),
        });
    }
    Item::Submenu {
        label: format!("Live bitrate ({})", format_bitrate(live.current_kbps)),
        items: sub,
    }
}

/// The status-first menu. `hide_controls` leaves out what changes the host
/// or ends a stream, as before.
pub fn menu(status: Status, app: Option<&str>, hide_controls: bool) -> Vec<Item> {
    menu_with_bitrate(status, app, hide_controls, None)
}

/// The status-first menu with optional live bitrate control while streaming.
/// Has zero extra items when idle or when `hide_controls` is enabled.
pub fn menu_with_bitrate(
    status: Status,
    app: Option<&str>,
    hide_controls: bool,
    bitrate: Option<LiveBitrate>,
) -> Vec<Item> {
    menu_with_work(status, app, hide_controls, bitrate, None)
}

/// The status-first menu with optional live bitrate control while streaming and
/// optional Workstation Mode status and disconnect control.
/// When `work` is `None`, the menu matches [`menu_with_bitrate`] exactly.
pub fn menu_with_work(
    status: Status,
    app: Option<&str>,
    hide_controls: bool,
    bitrate: Option<LiveBitrate>,
    work: Option<WorkStatus>,
) -> Vec<Item> {
    let mut items = Vec::new();
    match work {
        None => items.push(Item::Header(header(status, app))),
        Some(work) if status == Status::Idle => items.push(Item::Header(work_header(work))),
        Some(work) => {
            items.push(Item::Header(header(status, app)));
            items.push(Item::Header(work_header(work)));
        }
    }
    items.extend([
        Item::Separator,
        entry(Action::Open, "Open Rubylight"),
        entry(Action::PairDevice, "Pair a device"),
        entry(Action::EnterPin, "Enter PIN"),
    ]);
    if !hide_controls {
        items.push(Item::Separator);
        if status == Status::Streaming
            && let Some(live) = bitrate
        {
            items.push(bitrate_submenu(live));
        }
        // Quit the app first, then the streams: a separator keeps the
        // destructive app quit away from the stream stop under it.
        items.extend([
            Item::Entry {
                action: Action::QuitApp,
                label: match app {
                    Some(app) => format!("Quit {app}"),
                    None => "No app running".to_owned(),
                },
                enabled: app.is_some(),
                checked: false,
            },
            Item::Separator,
            Item::Entry {
                action: Action::StopSessions,
                label: "Stop streams and restore displays".to_owned(),
                // Nothing to stop while idle: grey it, like Quit app.
                enabled: status != Status::Idle,
                checked: false,
            },
        ]);
        if let Some(work) = work {
            items.extend([
                Item::Separator,
                Item::Entry {
                    action: Action::DisconnectWork,
                    label: disconnect_work_label(work),
                    enabled: work.can_disconnect(),
                    checked: false,
                },
            ]);
        }
    }
    items.extend([
        Item::Separator,
        entry(Action::CheckUpdates, "Check for updates"),
    ]);
    if !hide_controls {
        items.extend([
            entry(Action::BackupSettings, "Back up settings"),
            entry(Action::RestoreSettings, "Restore settings..."),
            Item::Separator,
            entry(Action::Restart, "Restart Rubylight"),
            entry(Action::Quit, "Quit Rubylight"),
        ]);
    }
    items
}

/// A label as a menu shows it: an ampersand would underline the next letter.
pub fn menu_label(label: &str) -> String {
    label.replace('&', "&&")
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;

#[cfg(test)]
mod work_tests {
    use super::*;

    fn entries(items: &[Item]) -> Vec<(Action, &str, bool)> {
        items
            .iter()
            .filter_map(|item| match item {
                Item::Entry {
                    action,
                    label,
                    enabled,
                    ..
                } => Some((*action, label.as_str(), *enabled)),
                _ => None,
            })
            .collect()
    }

    fn headers(items: &[Item]) -> Vec<&str> {
        items
            .iter()
            .filter_map(|item| match item {
                Item::Header(label) => Some(label.as_str()),
                _ => None,
            })
            .collect()
    }

    fn assert_clean_separators(items: &[Item]) {
        assert!(
            items
                .windows(2)
                .all(|pair| pair != [Item::Separator, Item::Separator]),
            "menu must not contain adjacent separators"
        );
        assert_ne!(items.first(), Some(&Item::Separator));
        assert_ne!(items.last(), Some(&Item::Separator));
    }

    #[test]
    fn work_header_formats_every_compact_truthful_state() {
        assert_eq!(work_header(WorkStatus::default()), "Work: no remote access");
        assert_eq!(
            work_header(WorkStatus {
                controller: true,
                ..Default::default()
            }),
            "Work: controller"
        );
        assert_eq!(
            work_header(WorkStatus {
                controller: true,
                viewers: 1,
                ..Default::default()
            }),
            "Work: controller, 1 viewer"
        );
        assert_eq!(
            work_header(WorkStatus {
                controller: true,
                viewers: 3,
                ..Default::default()
            }),
            "Work: controller, 3 viewers"
        );
        assert_eq!(
            work_header(WorkStatus {
                viewers: 2,
                ..Default::default()
            }),
            "Work: 2 viewers"
        );
        assert_eq!(
            work_header(WorkStatus {
                pending: true,
                ..Default::default()
            }),
            "Work: request pending"
        );
        assert_eq!(
            work_header(WorkStatus {
                controller: true,
                viewers: 1,
                pending: true,
                ..Default::default()
            }),
            "Work: controller, 1 viewer, request pending"
        );
        assert_eq!(
            work_header(WorkStatus {
                stopping: true,
                ..Default::default()
            }),
            "Work: disconnecting"
        );
        // Disconnect in progress takes precedence over pending and adds approval only when required.
        let stopping = work_header(WorkStatus {
            controller: true,
            viewers: 2,
            pending: true,
            stopping: true,
            approval_required: true,
            shortcut: true,
        });
        assert_eq!(
            stopping,
            "Work: controller, 2 viewers, disconnecting, further approval at PC"
        );
        assert!(!stopping.contains("request pending"));
        assert!(!stopping.contains(WORK_DISCONNECT_SHORTCUT));

        let no_approval = work_header(WorkStatus {
            controller: true,
            viewers: 1,
            approval_required: false,
            shortcut: true,
            ..Default::default()
        });
        assert!(!no_approval.contains("approval"));
        assert!(!no_approval.contains(WORK_DISCONNECT_SHORTCUT));

        assert_eq!(
            work_header(WorkStatus {
                approval_required: true,
                ..Default::default()
            }),
            "Work: no remote access, further approval at PC"
        );
    }

    #[test]
    fn work_none_preserves_entire_previous_menu_and_badge() {
        let bitrate = Some(LiveBitrate {
            current_kbps: 50_000,
            ceiling_kbps: 100_000,
        });
        for status in Status::ALL {
            assert_eq!(badge_status(status, None), status);
            for app in [None, Some("Portal 2")] {
                for hide_controls in [false, true] {
                    for rate in [None, bitrate] {
                        assert_eq!(
                            menu_with_work(status, app, hide_controls, rate, None),
                            menu_with_bitrate(status, app, hide_controls, rate),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn work_active_without_gaming_does_not_enable_gaming_controls() {
        let bitrate = Some(LiveBitrate {
            current_kbps: 50_000,
            ceiling_kbps: 100_000,
        });
        let with_shortcut = WorkStatus {
            controller: true,
            viewers: 1,
            shortcut: true,
            ..Default::default()
        };
        assert_eq!(
            badge_status(Status::Idle, Some(with_shortcut)),
            Status::Streaming
        );

        let items = menu_with_work(Status::Idle, None, false, bitrate, Some(with_shortcut));
        assert_clean_separators(&items);
        assert_eq!(headers(&items), ["Work: controller, 1 viewer"]);
        assert!(
            !items
                .iter()
                .any(|item| matches!(item, Item::Submenu { .. }))
        );

        let list = entries(&items);
        assert!(list.contains(&(Action::QuitApp, "No app running", false)));
        assert!(list.contains(&(
            Action::StopSessions,
            "Stop streams and restore displays",
            false,
        )));
        assert!(list.contains(&(
            Action::DisconnectWork,
            "Disconnect Work\tCtrl+Alt+Shift+End",
            true,
        )));

        let stop_at = items
            .iter()
            .position(|item| {
                matches!(
                    item,
                    Item::Entry {
                        action: Action::StopSessions,
                        ..
                    }
                )
            })
            .unwrap();
        assert_eq!(items[stop_at + 1], Item::Separator);
        assert!(matches!(
            &items[stop_at + 2],
            Item::Entry {
                action: Action::DisconnectWork,
                enabled: true,
                ..
            }
        ));

        // Without shortcut, the hotkey hint must be omitted; viewers-only and pending-only still allow disconnect.
        for work in [
            WorkStatus {
                viewers: 2,
                ..Default::default()
            },
            WorkStatus {
                pending: true,
                ..Default::default()
            },
        ] {
            assert_eq!(badge_status(Status::Idle, Some(work)), Status::Streaming);
            let items = menu_with_work(Status::Idle, None, false, None, Some(work));
            assert_clean_separators(&items);
            assert!(entries(&items).contains(&(Action::DisconnectWork, "Disconnect Work", true)));
        }
    }

    #[test]
    fn stopping_and_inactive_work_disable_disconnect_work() {
        let stopping = WorkStatus {
            controller: true,
            viewers: 1,
            pending: true,
            stopping: true,
            approval_required: true,
            shortcut: true,
        };
        assert!(stopping.is_active());
        assert!(!stopping.can_disconnect());
        assert_eq!(
            badge_status(Status::Idle, Some(stopping)),
            Status::Streaming
        );

        let items = menu_with_work(Status::Idle, None, false, None, Some(stopping));
        assert_clean_separators(&items);
        assert_eq!(
            headers(&items),
            ["Work: controller, 1 viewer, disconnecting, further approval at PC"]
        );
        assert!(entries(&items).contains(&(
            Action::DisconnectWork,
            "Disconnect Work\tCtrl+Alt+Shift+End",
            false,
        )));

        let inactive = WorkStatus {
            approval_required: true,
            ..Default::default()
        };
        assert!(!inactive.is_active());
        assert!(!inactive.can_disconnect());
        assert_eq!(badge_status(Status::Idle, Some(inactive)), Status::Idle);

        let items = menu_with_work(Status::Idle, None, false, None, Some(inactive));
        assert_clean_separators(&items);
        assert_eq!(
            headers(&items),
            ["Work: no remote access, further approval at PC"]
        );
        assert!(entries(&items).contains(&(Action::DisconnectWork, "Disconnect Work", false)));
    }

    #[test]
    fn simultaneous_gaming_and_work_preserve_both_and_never_mask_paused_or_error() {
        let work = WorkStatus {
            controller: true,
            viewers: 2,
            approval_required: true,
            shortcut: true,
            ..Default::default()
        };
        let bitrate = Some(LiveBitrate {
            current_kbps: 50_000,
            ceiling_kbps: 100_000,
        });

        let streaming = menu_with_work(
            Status::Streaming,
            Some("Portal 2"),
            false,
            bitrate,
            Some(work),
        );
        assert_clean_separators(&streaming);
        assert_eq!(
            badge_status(Status::Streaming, Some(work)),
            Status::Streaming
        );
        assert_eq!(
            headers(&streaming),
            [
                "Streaming Portal 2",
                "Work: controller, 2 viewers, further approval at PC",
            ]
        );
        assert!(
            streaming
                .iter()
                .any(|item| matches!(item, Item::Submenu { .. }))
        );
        let list = entries(&streaming);
        assert!(list.contains(&(Action::QuitApp, "Quit Portal 2", true)));
        assert!(list.contains(&(
            Action::StopSessions,
            "Stop streams and restore displays",
            true,
        )));
        assert!(list.contains(&(
            Action::DisconnectWork,
            "Disconnect Work\tCtrl+Alt+Shift+End",
            true,
        )));

        assert_eq!(
            badge_status(Status::Attention, Some(work)),
            Status::Attention
        );
        let paused = menu_with_work(Status::Attention, Some("Portal 2"), false, None, Some(work));
        assert_clean_separators(&paused);
        assert_eq!(
            headers(&paused),
            [
                "Needs attention: Portal 2 is paused",
                "Work: controller, 2 viewers, further approval at PC",
            ]
        );
        assert!(entries(&paused).contains(&(
            Action::StopSessions,
            "Stop streams and restore displays",
            true
        )));
        assert!(entries(&paused).contains(&(
            Action::DisconnectWork,
            "Disconnect Work\tCtrl+Alt+Shift+End",
            true,
        )));

        assert_eq!(badge_status(Status::Error, Some(work)), Status::Error);
        let error = menu_with_work(Status::Error, Some("Portal 2"), false, None, Some(work));
        assert_clean_separators(&error);
        assert_eq!(
            headers(&error),
            [
                "Needs attention: Portal 2 closed right after it started",
                "Work: controller, 2 viewers, further approval at PC",
            ]
        );
    }

    #[test]
    fn hidden_controls_keeps_work_status_header_and_hides_disconnect_work() {
        let work = WorkStatus {
            controller: true,
            viewers: 1,
            approval_required: true,
            shortcut: true,
            ..Default::default()
        };
        let bitrate = Some(LiveBitrate {
            current_kbps: 50_000,
            ceiling_kbps: 100_000,
        });

        let work_only = menu_with_work(Status::Idle, None, true, None, Some(work));
        assert_clean_separators(&work_only);
        assert_eq!(
            headers(&work_only),
            ["Work: controller, 1 viewer, further approval at PC"]
        );
        assert_eq!(
            entries(&work_only),
            [
                (Action::Open, "Open Rubylight", true),
                (Action::PairDevice, "Pair a device", true),
                (Action::EnterPin, "Enter PIN", true),
                (Action::CheckUpdates, "Check for updates", true),
            ]
        );

        let both = menu_with_work(
            Status::Streaming,
            Some("Portal 2"),
            true,
            bitrate,
            Some(work),
        );
        assert_clean_separators(&both);
        assert_eq!(
            headers(&both),
            [
                "Streaming Portal 2",
                "Work: controller, 1 viewer, further approval at PC",
            ]
        );
        assert!(!both.iter().any(|item| matches!(item, Item::Submenu { .. })));
        assert_eq!(
            entries(&both),
            [
                (Action::Open, "Open Rubylight", true),
                (Action::PairDevice, "Pair a device", true),
                (Action::EnterPin, "Enter PIN", true),
                (Action::CheckUpdates, "Check for updates", true),
            ]
        );
    }
}
