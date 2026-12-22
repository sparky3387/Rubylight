//! Shared host and Nightjar workspace model for Workstation Mode
//! (`docs/designs/32-workstation-mode.md`).
//!
//! Workspaces hold only bounded display names, template categories, nonzero opaque catalog and
//! reopen identifiers, and per-device display/window geometry. They never carry raw paths,
//! command lines, credentials or secrets, and layout restoration is a pure deterministic
//! calculation with no OS calls.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

mod topology;
pub use topology::Topology;

/// Maximum UTF-8 byte length of [`Workspace::name`].
pub const MAX_NAME_BYTES: usize = 128;
/// Maximum number of applications in one [`Workspace`].
pub const MAX_APPLICATIONS: usize = 32;
/// Maximum number of displays in one [`Layout`].
pub const MAX_DISPLAYS: usize = 16;
/// Maximum number of window placements in one [`Layout`].
pub const MAX_WINDOWS: usize = MAX_APPLICATIONS;
/// Minimum effective oriented display width or height in pixels.
pub const MIN_DISPLAY_DIMENSION: u32 = 240;
/// Maximum effective oriented display width or height in pixels.
pub const MAX_DISPLAY_DIMENSION: u32 = 16_384;
/// Minimum supported display scale factor in percent (`50%`).
pub const MIN_SCALE_PCT: u16 = 50;
/// Default display scale factor in percent (`100%` / 96 DPI).
pub const DEFAULT_SCALE_PCT: u16 = 100;
/// Maximum supported display scale factor in percent (`500%`).
pub const MAX_SCALE_PCT: u16 = 500;
/// Minimum saved or restored window width in pixels.
pub const MIN_WINDOW_WIDTH: u32 = 160;
/// Minimum saved or restored window height in pixels.
pub const MIN_WINDOW_HEIGHT: u32 = 120;

/// Built-in workspace template category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Template {
    Development,
    Office,
    Creative,
    #[default]
    General,
}

/// One approved application entry inside a [`Workspace`].
///
/// Both `id` and an optional `reopen` reference are nonzero opaque numeric identifiers resolved
/// against the host's approved catalog; free paths, commands and secrets are never stored here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Application {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen: Option<u64>,
}

/// Named set of approved applications for a saved workstation workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub name: String,
    pub template: Template,
    pub applications: Vec<Application>,
}

/// Effective orientation of a [`Display`], matching its oriented `(width, height)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    #[default]
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

impl Orientation {
    /// Returns whether `width` and `height` agree with this orientation.
    pub const fn matches_dimensions(self, width: u32, height: u32) -> bool {
        match self {
            Self::Landscape | Self::LandscapeFlipped => width >= height,
            Self::Portrait | Self::PortraitFlipped => height >= width,
        }
    }
}

/// Geometry, DPI scale and orientation of one display in virtual desktop pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Display {
    /// Nonzero opaque display identifier within a [`Layout`].
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_pct: u16,
    #[serde(default)]
    pub orientation: Orientation,
    #[serde(default)]
    pub primary: bool,
}

/// Presentation state of a placed workspace window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    #[default]
    Normal,
    Maximized,
    Minimized,
}

/// Saved window geometry and monitor preference for one workspace application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// Nonzero opaque application identifier; must appear in [`Workspace::applications`].
    pub app_id: u64,
    /// Preferred display identifier; must appear in [`Layout::displays`].
    pub display_id: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub state: WindowState,
    #[serde(default)]
    pub z_order: u16,
}

/// Per-device display arrangement and window placements for a [`Workspace`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub displays: Vec<Display>,
    pub windows: Vec<Placement>,
}

/// How a window placement was adjusted during [`Layout::restore_for_displays`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemapAction {
    /// Kept its saved display and exact geometry.
    Unchanged,
    /// Stayed on the same display with position or size adjusted for bounds or DPI.
    Adjusted,
    /// Moved to the target primary display because its saved monitor disappeared.
    ReassignedDisplay,
}

/// Deterministic per-window audit entry returned by [`Layout::restore_for_displays`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemappedWindow {
    pub app_id: u64,
    pub original_display_id: u64,
    pub display_id: u64,
    pub action: RemapAction,
}

/// Pure, deterministic result of remapping a saved [`Layout`] onto live target displays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestorePlan {
    pub layout: Layout,
    pub remapped: Vec<RemappedWindow>,
}

/// Structured reason why a [`Workspace`] or [`Layout`] failed validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ValidationError {
    EmptyName,
    NameTooLong {
        max_bytes: usize,
        actual_bytes: usize,
    },
    InvalidNameCharacter,
    TooManyApplications {
        max: usize,
        actual: usize,
    },
    ZeroApplicationId,
    ZeroReopenId {
        app_id: u64,
    },
    DuplicateApplication {
        app_id: u64,
    },
    EmptyDisplays,
    TooManyDisplays {
        max: usize,
        actual: usize,
    },
    ZeroDisplayId,
    DuplicateDisplay {
        display_id: u64,
    },
    InvalidDisplaySize {
        display_id: u64,
        width: u32,
        height: u32,
    },
    InvalidDisplayScale {
        display_id: u64,
        scale_pct: u16,
    },
    OrientationMismatch {
        display_id: u64,
        orientation: Orientation,
        width: u32,
        height: u32,
    },
    DisplayOverflow {
        display_id: u64,
    },
    OverlappingDisplays {
        first_id: u64,
        second_id: u64,
    },
    MissingPrimaryDisplay,
    MultiplePrimaryDisplays,
    TooManyWindows {
        max: usize,
        actual: usize,
    },
    UnknownApplication {
        app_id: u64,
    },
    DuplicatePlacement {
        app_id: u64,
    },
    UnknownDisplay {
        app_id: u64,
        display_id: u64,
    },
    InvalidWindowSize {
        app_id: u64,
        width: u32,
        height: u32,
    },
    WindowOverflow {
        app_id: u64,
    },
    OffscreenPlacement {
        app_id: u64,
        display_id: u64,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EmptyName => f.write_str("workspace name must not be empty"),
            Self::NameTooLong {
                max_bytes,
                actual_bytes,
            } => write!(
                f,
                "workspace name exceeds {max_bytes} UTF-8 bytes ({actual_bytes} bytes)"
            ),
            Self::InvalidNameCharacter => {
                f.write_str("workspace name must not contain control or line-break characters")
            }
            Self::TooManyApplications { max, actual } => {
                write!(f, "workspace has {actual} applications (maximum {max})")
            }
            Self::ZeroApplicationId => f.write_str("application id must be nonzero"),
            Self::ZeroReopenId { app_id } => {
                write!(f, "application {app_id} reopen reference must be nonzero")
            }
            Self::DuplicateApplication { app_id } => {
                write!(f, "duplicate application id {app_id} in workspace")
            }
            Self::EmptyDisplays => f.write_str("layout must contain at least one display"),
            Self::TooManyDisplays { max, actual } => {
                write!(f, "layout has {actual} displays (maximum {max})")
            }
            Self::ZeroDisplayId => f.write_str("display id must be nonzero"),
            Self::DuplicateDisplay { display_id } => {
                write!(f, "duplicate display id {display_id} in layout")
            }
            Self::InvalidDisplaySize {
                display_id,
                width,
                height,
            } => write!(
                f,
                "display {display_id} dimensions {width}x{height} are outside allowed bounds"
            ),
            Self::InvalidDisplayScale {
                display_id,
                scale_pct,
            } => write!(
                f,
                "display {display_id} scale {scale_pct}% is outside {MIN_SCALE_PCT}%..={MAX_SCALE_PCT}%"
            ),
            Self::OrientationMismatch {
                display_id,
                orientation,
                width,
                height,
            } => write!(
                f,
                "display {display_id} orientation {orientation:?} does not match {width}x{height}"
            ),
            Self::DisplayOverflow { display_id } => {
                write!(
                    f,
                    "display {display_id} geometry overflows coordinate bounds"
                )
            }
            Self::OverlappingDisplays {
                first_id,
                second_id,
            } => write!(f, "displays {first_id} and {second_id} overlap"),
            Self::MissingPrimaryDisplay => {
                f.write_str("layout must designate exactly one primary display")
            }
            Self::MultiplePrimaryDisplays => {
                f.write_str("layout must not designate more than one primary display")
            }
            Self::TooManyWindows { max, actual } => {
                write!(f, "layout has {actual} windows (maximum {max})")
            }
            Self::UnknownApplication { app_id } => {
                write!(f, "placement references unknown application {app_id}")
            }
            Self::DuplicatePlacement { app_id } => {
                write!(f, "duplicate window placement for application {app_id}")
            }
            Self::UnknownDisplay { app_id, display_id } => write!(
                f,
                "placement for application {app_id} references unknown display {display_id}"
            ),
            Self::InvalidWindowSize {
                app_id,
                width,
                height,
            } => write!(
                f,
                "window for application {app_id} dimensions {width}x{height} are outside allowed bounds"
            ),
            Self::WindowOverflow { app_id } => {
                write!(
                    f,
                    "window for application {app_id} geometry overflows coordinate bounds"
                )
            }
            Self::OffscreenPlacement { app_id, display_id } => write!(
                f,
                "window for application {app_id} extends outside display {display_id}"
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

impl Workspace {
    /// Validate the draft before dispatching a save or rename. Keep the
    /// same UTF-8 byte limit in the editor, sync request and durable storage.
    pub fn validate_name(name: &str) -> Result<(), ValidationError> {
        if name.len() > MAX_NAME_BYTES {
            return Err(ValidationError::NameTooLong {
                max_bytes: MAX_NAME_BYTES,
                actual_bytes: name.len(),
            });
        }
        if name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        {
            return Err(ValidationError::InvalidNameCharacter);
        }
        if name.trim().is_empty() {
            return Err(ValidationError::EmptyName);
        }
        Ok(())
    }

    /// Validate workspace name, count limits, nonzero opaque IDs and uniqueness.
    pub fn validate(&self) -> Result<(), ValidationError> {
        Self::validate_name(&self.name)?;
        if self.applications.len() > MAX_APPLICATIONS {
            return Err(ValidationError::TooManyApplications {
                max: MAX_APPLICATIONS,
                actual: self.applications.len(),
            });
        }
        let mut seen = BTreeSet::new();
        for app in &self.applications {
            if app.id == 0 {
                return Err(ValidationError::ZeroApplicationId);
            }
            if app.reopen == Some(0) {
                return Err(ValidationError::ZeroReopenId { app_id: app.id });
            }
            if !seen.insert(app.id) {
                return Err(ValidationError::DuplicateApplication { app_id: app.id });
            }
        }
        Ok(())
    }
}

impl Layout {
    /// Build a single-display layout at origin `(0, 0)` with default `100%` scale and orientation
    /// inferred from `(width, height)`.
    pub fn single_display(width: u32, height: u32) -> Self {
        let orientation = if height > width {
            Orientation::Portrait
        } else {
            Orientation::Landscape
        };
        Self {
            displays: vec![Display {
                id: 1,
                x: 0,
                y: 0,
                width,
                height,
                scale_pct: DEFAULT_SCALE_PCT,
                orientation,
                primary: true,
            }],
            windows: Vec::new(),
        }
    }

    /// Validate a standalone display topology without window placements.
    pub fn validate_displays(displays: &[Display]) -> Result<(), ValidationError> {
        validate_display_slice(displays).map(|_| ())
    }

    /// Validate `workspace`, display topology, window membership, duplication, bounds and
    /// arithmetic overflow.
    pub fn validate(&self, workspace: &Workspace) -> Result<(), ValidationError> {
        workspace.validate()?;
        let display_map = validate_display_slice(&self.displays)?;

        if self.windows.len() > MAX_WINDOWS {
            return Err(ValidationError::TooManyWindows {
                max: MAX_WINDOWS,
                actual: self.windows.len(),
            });
        }

        let app_ids: BTreeSet<u64> = workspace.applications.iter().map(|app| app.id).collect();
        let mut seen_windows = BTreeSet::new();
        for window in &self.windows {
            if window.app_id == 0 {
                return Err(ValidationError::ZeroApplicationId);
            }
            if !app_ids.contains(&window.app_id) {
                return Err(ValidationError::UnknownApplication {
                    app_id: window.app_id,
                });
            }
            if !seen_windows.insert(window.app_id) {
                return Err(ValidationError::DuplicatePlacement {
                    app_id: window.app_id,
                });
            }
            if window.display_id == 0 {
                return Err(ValidationError::ZeroDisplayId);
            }
            let Some(&(display, d_right, d_bottom)) = display_map.get(&window.display_id) else {
                return Err(ValidationError::UnknownDisplay {
                    app_id: window.app_id,
                    display_id: window.display_id,
                });
            };
            if !(MIN_WINDOW_WIDTH..=MAX_DISPLAY_DIMENSION).contains(&window.width)
                || !(MIN_WINDOW_HEIGHT..=MAX_DISPLAY_DIMENSION).contains(&window.height)
            {
                return Err(ValidationError::InvalidWindowSize {
                    app_id: window.app_id,
                    width: window.width,
                    height: window.height,
                });
            }
            let Some((w_right, w_bottom)) =
                checked_bounds(window.x, window.y, window.width, window.height)
            else {
                return Err(ValidationError::WindowOverflow {
                    app_id: window.app_id,
                });
            };
            if window.x < display.x
                || window.y < display.y
                || w_right > d_right
                || w_bottom > d_bottom
            {
                return Err(ValidationError::OffscreenPlacement {
                    app_id: window.app_id,
                    display_id: window.display_id,
                });
            }
        }
        Ok(())
    }

    /// Deterministically remap this saved layout onto `target_displays` with no OS changes.
    ///
    /// Both `self` (against `workspace`) and `target_displays` are validated first. Each window:
    /// * stays on its saved display ID when present, or falls back to the target primary display
    ///   when its saved display disappeared;
    /// * scales its size and display-local offset by the target/source DPI ratio using integer
    ///   round-half-up math;
    /// * fills its target display when [`WindowState::Maximized`] and the display geometry or DPI
    ///   changed;
    /// * clamps dimensions to `[MIN_WINDOW_*, dst.*]` and origin to keep the entire window
    ///   visible and fitting inside its target display.
    pub fn restore_for_displays(
        &self,
        workspace: &Workspace,
        target_displays: &[Display],
    ) -> Result<RestorePlan, ValidationError> {
        self.validate(workspace)?;
        let target_map = validate_display_slice(target_displays)?;
        let source_map: BTreeMap<u64, Display> =
            self.displays.iter().copied().map(|d| (d.id, d)).collect();
        let primary_target = target_displays
            .iter()
            .copied()
            .find(|d| d.primary)
            .ok_or(ValidationError::MissingPrimaryDisplay)?;

        let mut windows = Vec::with_capacity(self.windows.len());
        let mut remapped = Vec::with_capacity(self.windows.len());

        for &window in &self.windows {
            let src = source_map[&window.display_id];
            let (dst, reassigned) = match target_map.get(&window.display_id) {
                Some(&(display, _, _)) => (display, false),
                None => (primary_target, true),
            };
            let next = remap_placement(window, src, dst);
            let action = if reassigned {
                RemapAction::ReassignedDisplay
            } else if next == window {
                RemapAction::Unchanged
            } else {
                RemapAction::Adjusted
            };
            windows.push(next);
            remapped.push(RemappedWindow {
                app_id: window.app_id,
                original_display_id: window.display_id,
                display_id: dst.id,
                action,
            });
        }

        let layout = Layout {
            displays: target_displays.to_vec(),
            windows,
        };
        debug_assert_eq!(layout.validate(workspace), Ok(()));
        Ok(RestorePlan { layout, remapped })
    }
}

fn checked_bounds(x: i32, y: i32, width: u32, height: u32) -> Option<(i32, i32)> {
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    Some((x.checked_add(w)?, y.checked_add(h)?))
}

fn validate_display_slice(
    displays: &[Display],
) -> Result<BTreeMap<u64, (Display, i32, i32)>, ValidationError> {
    if displays.is_empty() {
        return Err(ValidationError::EmptyDisplays);
    }
    if displays.len() > MAX_DISPLAYS {
        return Err(ValidationError::TooManyDisplays {
            max: MAX_DISPLAYS,
            actual: displays.len(),
        });
    }

    let mut map = BTreeMap::new();
    let mut bounds: Vec<(Display, i32, i32)> = Vec::with_capacity(displays.len());
    let mut primary_count = 0usize;

    for &display in displays {
        if display.id == 0 {
            return Err(ValidationError::ZeroDisplayId);
        }
        if map.contains_key(&display.id) {
            return Err(ValidationError::DuplicateDisplay {
                display_id: display.id,
            });
        }
        if !(MIN_DISPLAY_DIMENSION..=MAX_DISPLAY_DIMENSION).contains(&display.width)
            || !(MIN_DISPLAY_DIMENSION..=MAX_DISPLAY_DIMENSION).contains(&display.height)
        {
            return Err(ValidationError::InvalidDisplaySize {
                display_id: display.id,
                width: display.width,
                height: display.height,
            });
        }
        if !(MIN_SCALE_PCT..=MAX_SCALE_PCT).contains(&display.scale_pct) {
            return Err(ValidationError::InvalidDisplayScale {
                display_id: display.id,
                scale_pct: display.scale_pct,
            });
        }
        if !display
            .orientation
            .matches_dimensions(display.width, display.height)
        {
            return Err(ValidationError::OrientationMismatch {
                display_id: display.id,
                orientation: display.orientation,
                width: display.width,
                height: display.height,
            });
        }
        let Some((right, bottom)) =
            checked_bounds(display.x, display.y, display.width, display.height)
        else {
            return Err(ValidationError::DisplayOverflow {
                display_id: display.id,
            });
        };
        if display.primary {
            primary_count += 1;
        }
        for &(other, other_right, other_bottom) in &bounds {
            if display.x < other_right
                && other.x < right
                && display.y < other_bottom
                && other.y < bottom
            {
                return Err(ValidationError::OverlappingDisplays {
                    first_id: other.id,
                    second_id: display.id,
                });
            }
        }
        bounds.push((display, right, bottom));
        map.insert(display.id, (display, right, bottom));
    }

    match primary_count {
        0 => Err(ValidationError::MissingPrimaryDisplay),
        1 => Ok(map),
        _ => Err(ValidationError::MultiplePrimaryDisplays),
    }
}

fn same_display_geometry_and_dpi(a: Display, b: Display) -> bool {
    a.id == b.id
        && a.x == b.x
        && a.y == b.y
        && a.width == b.width
        && a.height == b.height
        && a.scale_pct == b.scale_pct
}

fn scale_u32(value: u32, from_scale: u16, to_scale: u16) -> u32 {
    if from_scale == to_scale {
        return value;
    }
    let from = u64::from(from_scale);
    let to = u64::from(to_scale);
    let scaled = (u64::from(value) * to + from / 2) / from;
    u32::try_from(scaled).unwrap_or(u32::MAX)
}

fn remap_placement(window: Placement, src: Display, dst: Display) -> Placement {
    if same_display_geometry_and_dpi(src, dst) {
        return window;
    }
    if window.state == WindowState::Maximized {
        return Placement {
            app_id: window.app_id,
            display_id: dst.id,
            x: dst.x,
            y: dst.y,
            width: dst.width,
            height: dst.height,
            state: WindowState::Maximized,
            z_order: window.z_order,
        };
    }

    let rel_x = u32::try_from(i64::from(window.x) - i64::from(src.x)).unwrap_or(0);
    let rel_y = u32::try_from(i64::from(window.y) - i64::from(src.y)).unwrap_or(0);

    let width =
        scale_u32(window.width, src.scale_pct, dst.scale_pct).clamp(MIN_WINDOW_WIDTH, dst.width);
    let height =
        scale_u32(window.height, src.scale_pct, dst.scale_pct).clamp(MIN_WINDOW_HEIGHT, dst.height);

    let clamped_rx = scale_u32(rel_x, src.scale_pct, dst.scale_pct).min(dst.width - width);
    let clamped_ry = scale_u32(rel_y, src.scale_pct, dst.scale_pct).min(dst.height - height);

    let x = i32::try_from(i64::from(dst.x) + i64::from(clamped_rx)).unwrap_or(dst.x);
    let y = i32::try_from(i64::from(dst.y) + i64::from(clamped_ry)).unwrap_or(dst.y);

    Placement {
        app_id: window.app_id,
        display_id: dst.id,
        x,
        y,
        width,
        height,
        state: window.state,
        z_order: window.z_order,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_workspace() -> Workspace {
        Workspace {
            name: "Rust Dev".to_string(),
            template: Template::Development,
            applications: vec![
                Application {
                    id: 101,
                    reopen: Some(9001),
                },
                Application {
                    id: 202,
                    reopen: None,
                },
            ],
        }
    }

    fn display(
        id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_pct: u16,
        primary: bool,
    ) -> Display {
        Display {
            id,
            x,
            y,
            width,
            height,
            scale_pct,
            orientation: if height > width {
                Orientation::Portrait
            } else {
                Orientation::Landscape
            },
            primary,
        }
    }

    fn placement(
        app_id: u64,
        display_id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Placement {
        Placement {
            app_id,
            display_id,
            x,
            y,
            width,
            height,
            state: WindowState::Normal,
            z_order: 0,
        }
    }

    #[test]
    fn serde_round_trip_snake_case_and_deny_unknown_fields() {
        let ws = sample_workspace();
        let json = serde_json::to_string(&ws).unwrap();
        assert!(json.contains(r#""template":"development""#));
        assert!(!json.contains(r#""reopen":null"#));
        let decoded: Workspace = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, ws);

        // Unknown fields such as free paths, commands or secrets are rejected everywhere.
        assert!(
            serde_json::from_str::<Workspace>(
                r#"{"name":"Work","template":"general","applications":[],"command":"cmd.exe"}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<Application>(r#"{"id":1,"path":"C:\\app.exe"}"#).is_err());
        assert!(
            serde_json::from_str::<Display>(
                r#"{"id":1,"x":0,"y":0,"width":1920,"height":1080,"scale_pct":100,"orientation":"landscape","primary":true,"secret":"nope"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Placement>(
                r#"{"app_id":1,"display_id":1,"x":0,"y":0,"width":800,"height":600,"state":"normal","z_order":0,"title":"private"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Layout>(r#"{"displays":[],"windows":[],"extra":1}"#).is_err()
        );
        assert!(
            serde_json::from_str::<RemappedWindow>(
                r#"{"app_id":1,"original_display_id":1,"display_id":1,"action":"unchanged","extra":true}"#
            )
            .is_err()
        );

        // Verify all enum variants serialize in snake_case.
        assert_eq!(
            serde_json::to_string(&Template::Office).unwrap(),
            r#""office""#
        );
        assert_eq!(
            serde_json::to_string(&Template::Creative).unwrap(),
            r#""creative""#
        );
        assert_eq!(
            serde_json::to_string(&Template::General).unwrap(),
            r#""general""#
        );
        assert_eq!(
            serde_json::to_string(&Orientation::LandscapeFlipped).unwrap(),
            r#""landscape_flipped""#
        );
        assert_eq!(
            serde_json::to_string(&Orientation::PortraitFlipped).unwrap(),
            r#""portrait_flipped""#
        );
        assert_eq!(
            serde_json::to_string(&WindowState::Maximized).unwrap(),
            r#""maximized""#
        );
        assert_eq!(
            serde_json::to_string(&RemapAction::ReassignedDisplay).unwrap(),
            r#""reassigned_display""#
        );
    }

    #[test]
    fn workspace_name_and_application_validation() {
        let mut ws = sample_workspace();
        assert_eq!(ws.validate(), Ok(()));

        // Valid multi-byte UTF-8 within byte cap.
        ws.name = "開発ワークスペース".to_string();
        assert_eq!(ws.validate(), Ok(()));

        // Empty and whitespace-only names fail.
        ws.name = String::new();
        assert_eq!(ws.validate(), Err(ValidationError::EmptyName));
        ws.name = "   ".to_string();
        assert_eq!(ws.validate(), Err(ValidationError::EmptyName));

        // Control and Unicode line-break characters fail.
        ws.name = "Dev\nEnv".to_string();
        assert_eq!(ws.validate(), Err(ValidationError::InvalidNameCharacter));
        ws.name = "Dev\u{2028}Env".to_string();
        assert_eq!(ws.validate(), Err(ValidationError::InvalidNameCharacter));

        // UTF-8 byte bound enforced (exact max succeeds, max + 1/2 fails).
        ws.name = "a".repeat(MAX_NAME_BYTES);
        assert_eq!(ws.validate(), Ok(()));
        ws.name = "é".repeat((MAX_NAME_BYTES / 2) + 1);
        assert_eq!(
            ws.validate(),
            Err(ValidationError::NameTooLong {
                max_bytes: MAX_NAME_BYTES,
                actual_bytes: MAX_NAME_BYTES + 2,
            })
        );

        // Nonzero IDs, duplicate detection and count limit.
        ws = sample_workspace();
        ws.applications[0].id = 0;
        assert_eq!(ws.validate(), Err(ValidationError::ZeroApplicationId));

        ws = sample_workspace();
        ws.applications[0].reopen = Some(0);
        assert_eq!(
            ws.validate(),
            Err(ValidationError::ZeroReopenId { app_id: 101 })
        );

        ws = sample_workspace();
        ws.applications[1].id = 101;
        assert_eq!(
            ws.validate(),
            Err(ValidationError::DuplicateApplication { app_id: 101 })
        );

        ws = sample_workspace();
        ws.applications = (1..=(MAX_APPLICATIONS as u64 + 1))
            .map(|id| Application { id, reopen: None })
            .collect();
        assert_eq!(
            ws.validate(),
            Err(ValidationError::TooManyApplications {
                max: MAX_APPLICATIONS,
                actual: MAX_APPLICATIONS + 1,
            })
        );
    }

    #[test]
    fn single_display_constructor_supports_landscape_portrait_and_square() {
        let ws = sample_workspace();

        let landscape = Layout::single_display(1920, 1080);
        assert_eq!(landscape.displays.len(), 1);
        assert_eq!(landscape.displays[0].id, 1);
        assert_eq!(landscape.displays[0].orientation, Orientation::Landscape);
        assert_eq!(landscape.displays[0].scale_pct, DEFAULT_SCALE_PCT);
        assert!(landscape.displays[0].primary);
        assert!(landscape.windows.is_empty());
        assert_eq!(landscape.validate(&ws), Ok(()));

        let portrait = Layout::single_display(1080, 1920);
        assert_eq!(portrait.displays[0].orientation, Orientation::Portrait);
        assert_eq!(portrait.validate(&ws), Ok(()));

        let square = Layout::single_display(1080, 1080);
        assert_eq!(square.displays[0].orientation, Orientation::Landscape);
        assert_eq!(square.validate(&ws), Ok(()));

        let invalid = Layout::single_display(0, 1080);
        assert_eq!(
            invalid.validate(&ws),
            Err(ValidationError::InvalidDisplaySize {
                display_id: 1,
                width: 0,
                height: 1080,
            })
        );
    }

    #[test]
    fn layout_validates_displays_geometry_scale_orientation_and_overflow() {
        let ws = sample_workspace();

        assert_eq!(
            Layout {
                displays: vec![],
                windows: vec![],
            }
            .validate(&ws),
            Err(ValidationError::EmptyDisplays)
        );

        // Zero display ID.
        let mut layout = Layout::single_display(1920, 1080);
        layout.displays[0].id = 0;
        assert_eq!(layout.validate(&ws), Err(ValidationError::ZeroDisplayId));

        // Duplicate display ID.
        let layout = Layout {
            displays: vec![
                display(1, 0, 0, 1920, 1080, 100, true),
                display(1, 1920, 0, 1920, 1080, 100, false),
            ],
            windows: vec![],
        };
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::DuplicateDisplay { display_id: 1 })
        );

        // Scale out of bounds.
        let mut layout = Layout::single_display(1920, 1080);
        layout.displays[0].scale_pct = 25;
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::InvalidDisplayScale {
                display_id: 1,
                scale_pct: 25,
            })
        );
        layout.displays[0].scale_pct = 501;
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::InvalidDisplayScale {
                display_id: 1,
                scale_pct: 501,
            })
        );

        // Orientation mismatch.
        let mut layout = Layout::single_display(1920, 1080);
        layout.displays[0].orientation = Orientation::Portrait;
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::OrientationMismatch {
                display_id: 1,
                orientation: Orientation::Portrait,
                width: 1920,
                height: 1080,
            })
        );

        // Arithmetic overflow on display X and Y bounds.
        let mut layout = Layout::single_display(1920, 1080);
        layout.displays[0].x = i32::MAX - 100;
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::DisplayOverflow { display_id: 1 })
        );
        let mut layout = Layout::single_display(1920, 1080);
        layout.displays[0].y = i32::MAX - 100;
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::DisplayOverflow { display_id: 1 })
        );

        // Overlapping displays rejected; edge-touching displays accepted.
        let overlapping = Layout {
            displays: vec![
                display(1, 0, 0, 1920, 1080, 100, true),
                display(2, 1919, 0, 1920, 1080, 100, false),
            ],
            windows: vec![],
        };
        assert_eq!(
            overlapping.validate(&ws),
            Err(ValidationError::OverlappingDisplays {
                first_id: 1,
                second_id: 2,
            })
        );

        let touching = Layout {
            displays: vec![
                display(1, -1920, 0, 1920, 1080, 100, false),
                display(2, 0, 0, 1920, 1080, 100, true),
            ],
            windows: vec![],
        };
        assert_eq!(touching.validate(&ws), Ok(()));

        // Primary display uniqueness.
        let no_primary = Layout {
            displays: vec![display(1, 0, 0, 1920, 1080, 100, false)],
            windows: vec![],
        };
        assert_eq!(
            no_primary.validate(&ws),
            Err(ValidationError::MissingPrimaryDisplay)
        );
        let two_primaries = Layout {
            displays: vec![
                display(1, 0, 0, 1920, 1080, 100, true),
                display(2, 1920, 0, 1920, 1080, 100, true),
            ],
            windows: vec![],
        };
        assert_eq!(
            two_primaries.validate(&ws),
            Err(ValidationError::MultiplePrimaryDisplays)
        );

        // Display count cap.
        let too_many = Layout {
            displays: (0..=MAX_DISPLAYS)
                .map(|i| {
                    display(
                        (i as u64) + 1,
                        (i as i32) * 1920,
                        0,
                        1920,
                        1080,
                        100,
                        i == 0,
                    )
                })
                .collect(),
            windows: vec![],
        };
        assert_eq!(
            too_many.validate(&ws),
            Err(ValidationError::TooManyDisplays {
                max: MAX_DISPLAYS,
                actual: MAX_DISPLAYS + 1,
            })
        );
    }

    #[test]
    fn layout_validates_window_membership_duplication_offscreen_and_overflow() {
        let ws = sample_workspace();
        let base_display = display(1, 0, 0, 1920, 1080, 100, true);

        // Unknown app membership.
        let layout = Layout {
            displays: vec![base_display],
            windows: vec![placement(999, 1, 0, 0, 800, 600)],
        };
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::UnknownApplication { app_id: 999 })
        );

        // Duplicate app placement.
        let layout = Layout {
            displays: vec![base_display],
            windows: vec![
                placement(101, 1, 0, 0, 800, 600),
                placement(101, 1, 100, 100, 800, 600),
            ],
        };
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::DuplicatePlacement { app_id: 101 })
        );

        // Unknown display membership.
        let layout = Layout {
            displays: vec![base_display],
            windows: vec![placement(101, 77, 0, 0, 800, 600)],
        };
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::UnknownDisplay {
                app_id: 101,
                display_id: 77,
            })
        );

        // Too-small window.
        let layout = Layout {
            displays: vec![base_display],
            windows: vec![placement(101, 1, 0, 0, MIN_WINDOW_WIDTH - 1, 600)],
        };
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::InvalidWindowSize {
                app_id: 101,
                width: MIN_WINDOW_WIDTH - 1,
                height: 600,
            })
        );

        // Arithmetic overflow on window right/bottom.
        let layout = Layout {
            displays: vec![base_display],
            windows: vec![placement(101, 1, i32::MAX - 10, 0, 800, 600)],
        };
        assert_eq!(
            layout.validate(&ws),
            Err(ValidationError::WindowOverflow { app_id: 101 })
        );

        // Offscreen by 1 pixel on each edge.
        for bad in [
            placement(101, 1, -1, 0, 800, 600),
            placement(101, 1, 0, -1, 800, 600),
            placement(101, 1, 1121, 0, 800, 600),
            placement(101, 1, 0, 481, 800, 600),
        ] {
            let layout = Layout {
                displays: vec![base_display],
                windows: vec![bad],
            };
            assert_eq!(
                layout.validate(&ws),
                Err(ValidationError::OffscreenPlacement {
                    app_id: 101,
                    display_id: 1,
                })
            );
        }
    }

    #[test]
    fn restore_remaps_disappeared_monitors_dpi_and_rotation_deterministically() {
        let ws = sample_workspace();
        let saved = Layout {
            displays: vec![
                display(1, 0, 0, 2560, 1440, 100, true),
                display(2, 2560, 0, 1920, 1080, 100, false),
            ],
            windows: vec![
                Placement {
                    app_id: 101,
                    display_id: 1,
                    x: 1600,
                    y: 400,
                    width: 800,
                    height: 600,
                    state: WindowState::Normal,
                    z_order: 2,
                },
                Placement {
                    app_id: 202,
                    display_id: 2,
                    x: 2660,
                    y: 100,
                    width: 1200,
                    height: 800,
                    state: WindowState::Normal,
                    z_order: 1,
                },
            ],
        };
        assert_eq!(saved.validate(&ws), Ok(()));

        // Monitor 2 disappears; Monitor 1 rotates to portrait and scales to 150% DPI.
        let target = vec![display(1, 0, 0, 1080, 1920, 150, true)];
        let plan = saved.restore_for_displays(&ws, &target).unwrap();
        assert_eq!(plan.layout.validate(&ws), Ok(()));

        // App 101 stayed on display 1: 800x600 @ 150% = 1200x900 -> width clamped to 1080,
        // offset x clamped to 0, y = 400 * 1.5 = 600 (600 + 900 <= 1920).
        let w1 = plan.layout.windows[0];
        assert_eq!(w1.display_id, 1);
        assert_eq!((w1.x, w1.y, w1.width, w1.height), (0, 600, 1080, 900));
        assert_eq!(w1.z_order, 2);
        assert_eq!(
            plan.remapped[0],
            RemappedWindow {
                app_id: 101,
                original_display_id: 1,
                display_id: 1,
                action: RemapAction::Adjusted,
            }
        );

        // App 202 moved from disappeared display 2 (local offset 100, 100) to primary display 1:
        // 1200x800 @ 150% = 1800x1200 -> width clamped to 1080, height 1200, x=0, y=150.
        let w2 = plan.layout.windows[1];
        assert_eq!(w2.display_id, 1);
        assert_eq!((w2.x, w2.y, w2.width, w2.height), (0, 150, 1080, 1200));
        assert_eq!(w2.z_order, 1);
        assert_eq!(
            plan.remapped[1],
            RemappedWindow {
                app_id: 202,
                original_display_id: 2,
                display_id: 1,
                action: RemapAction::ReassignedDisplay,
            }
        );

        // Idempotent when restored again against the same target displays.
        let second = plan.layout.restore_for_displays(&ws, &target).unwrap();
        assert_eq!(second.layout, plan.layout);
        assert!(
            second
                .remapped
                .iter()
                .all(|entry| entry.action == RemapAction::Unchanged)
        );
    }

    #[test]
    fn restore_scales_dpi_preserves_negative_origins_and_snaps_maximized() {
        let ws = sample_workspace();
        let saved = Layout {
            displays: vec![
                display(1, 0, 0, 3840, 2160, 200, true),
                display(2, 3840, 0, 1920, 1080, 100, false),
            ],
            windows: vec![
                Placement {
                    app_id: 101,
                    display_id: 1,
                    x: 200,
                    y: 100,
                    width: 240,
                    height: 180,
                    state: WindowState::Normal,
                    z_order: 1,
                },
                Placement {
                    app_id: 202,
                    display_id: 2,
                    x: 3840,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    state: WindowState::Maximized,
                    z_order: 0,
                },
            ],
        };

        // Display 1 drops from 200% to 100%; Display 2 moves left of primary with larger size.
        let target = vec![
            display(1, 0, 0, 1920, 1080, 100, true),
            display(2, -2560, 0, 2560, 1440, 125, false),
        ];
        let plan = saved.restore_for_displays(&ws, &target).unwrap();
        assert_eq!(plan.layout.validate(&ws), Ok(()));

        // 240x180 @ 200% -> 120x90 @ 100%, clamped UP to MIN_WINDOW_WIDTH x MIN_WINDOW_HEIGHT.
        let w1 = plan.layout.windows[0];
        assert_eq!(
            (w1.x, w1.y, w1.width, w1.height),
            (100, 50, MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        );
        assert_eq!(plan.remapped[0].action, RemapAction::Adjusted);

        // Maximized window fills moved/resized display 2 at negative origin.
        let w2 = plan.layout.windows[1];
        assert_eq!(w2.display_id, 2);
        assert_eq!((w2.x, w2.y, w2.width, w2.height), (-2560, 0, 2560, 1440));
        assert_eq!(w2.state, WindowState::Maximized);
        assert_eq!(plan.remapped[1].action, RemapAction::Adjusted);
    }

    #[test]
    fn restore_handles_extreme_i32_origins_without_overflow() {
        let ws = sample_workspace();
        let saved = Layout {
            displays: vec![display(1, i32::MIN, i32::MIN, 1920, 1080, 100, true)],
            windows: vec![placement(101, 1, i32::MIN + 100, i32::MIN + 50, 800, 600)],
        };
        assert_eq!(saved.validate(&ws), Ok(()));

        let target = vec![display(
            1,
            i32::MAX - 1920,
            i32::MAX - 1080,
            1920,
            1080,
            100,
            true,
        )];
        let plan = saved.restore_for_displays(&ws, &target).unwrap();
        assert_eq!(plan.layout.validate(&ws), Ok(()));
        let w = plan.layout.windows[0];
        assert_eq!(w.x, i32::MAX - 1920 + 100);
        assert_eq!(w.y, i32::MAX - 1080 + 50);

        // Minimized window preserves state while clamping its restored rect onto a smaller monitor.
        let mut minimized_saved = saved;
        minimized_saved.windows[0].state = WindowState::Minimized;
        let small = vec![display(9, 0, 0, 640, 480, 100, true)];
        let plan = minimized_saved.restore_for_displays(&ws, &small).unwrap();
        assert_eq!(plan.layout.validate(&ws), Ok(()));
        assert_eq!(plan.layout.windows[0].state, WindowState::Minimized);
        assert_eq!(plan.layout.windows[0].display_id, 9);
        assert_eq!(
            (
                plan.layout.windows[0].x,
                plan.layout.windows[0].y,
                plan.layout.windows[0].width,
                plan.layout.windows[0].height,
            ),
            (0, 0, 640, 480)
        );
        assert_eq!(plan.remapped[0].action, RemapAction::ReassignedDisplay);

        // Invalid target displays are refused cleanly.
        assert_eq!(
            minimized_saved.restore_for_displays(&ws, &[]),
            Err(ValidationError::EmptyDisplays)
        );
    }

    #[test]
    fn validation_error_display_and_serde() {
        let err = ValidationError::OffscreenPlacement {
            app_id: 101,
            display_id: 2,
        };
        assert!(err.to_string().contains("101"));
        let json = serde_json::to_string(&err).unwrap();
        assert_eq!(serde_json::from_str::<ValidationError>(&json).unwrap(), err);
        assert!(
            serde_json::from_str::<ValidationError>(
                r#"{"offscreen_placement":{"app_id":101,"display_id":2,"extra":true}}"#
            )
            .is_err()
        );
    }
}
