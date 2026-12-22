//! Non-blocking pre-launch and Stream Doctor hint when VRR is enabled under SteamOS Gamescope
//! while Steam's Performance Overlay (MangoApp) is confirmed Off (level 0).
//!
//! On SteamOS Gaming Mode, Gamescope bugs can stall or disable VRR frame pacing when Steam's
//! Performance Overlay is set to level 0 (`no_display=1`). Setting the overlay to level 1 or
//! higher works around the issue. This probe reads only session-supplied MangoHud/MangoApp
//! configuration and never blocks launching or overrides the user's VRR setting.
//!
//! Config state parsing follows `Nonary/moonlight-qt` (`packaging/flatpak/probe-steam-performance-overlay.cpp`,
//! commits `3f1bd7e5eb86`, `58a4dd309f2f`, and `aba1c92c66fe`, GPL-3.0). In Flatpak, Nightjar does
//! not grant `xdg-run/gamescope-stats` (a stale rotating symlink there can abort bubblewrap setup),
//! so the probe reads `MANGOHUD_CONFIGFILE` / `MANGOHUD_CONFIG` only when readable and leaves
//! unavailable or ambiguous states as [`OverlayState::Unknown`].

use std::path::Path;

use crate::strings::{en, tr};

/// English key for the localized pre-launch and Stream Doctor hint when Steam's Performance
/// Overlay is confirmed Off while VRR is enabled under SteamOS Gamescope.
pub const OVERLAY_VRR_HINT_EN: &str = en(
    "Steam Performance Overlay is off. Gamescope VRR can stall at level 0 — set Steam’s Performance Overlay to level 1 or higher.",
);

/// Maximum MangoHud config file size we read; SteamOS writes small text files (<1 KiB).
const MAX_CONFIG_BYTES: usize = 4096;

/// Observed state of Steam's Performance Overlay (MangoApp).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayState {
    /// Confirmed disabled (level 0, `no_display=1` without an active preset).
    Off,
    /// Confirmed enabled (level 1–4).
    On,
    /// Missing, unreadable, non-SteamOS, or ambiguous telemetry: never show a false warning.
    Unknown,
}

/// Environment snapshot inspected by [`detect_in`], kept injectable for pure unit tests.
#[derive(Clone, Debug, Default)]
pub struct ProbeEnv<'a> {
    pub steamos: bool,
    pub gamescope: bool,
    pub mangohud_configfile: Option<&'a Path>,
    pub mangohud_config: Option<&'a str>,
    pub xdg_runtime_dir: Option<&'a Path>,
    pub gamescope_stats: Option<&'a str>,
    pub steam_use_mangoapp: bool,
    pub in_flatpak: bool,
}

/// Returns true when an `os-release` file identifies SteamOS (`ID=steamos`).
pub fn is_steamos_os_release(text: &str) -> bool {
    text.lines().any(|line| {
        let Some((key, raw)) = line.trim().split_once('=') else {
            return false;
        };
        if key.trim() != "ID" {
            return false;
        }
        let val = raw.trim().trim_matches(|c| c == '"' || c == '\'');
        val.eq_ignore_ascii_case("steamos")
    })
}

/// Parses a newline-separated MangoHud/MangoApp config file (`MANGOHUD_CONFIGFILE`).
///
/// Mirrors `configState()` from `Nonary/moonlight-qt` (`probe-steam-performance-overlay.cpp`,
/// GPL-3.0): strips `#` comments, rejects duplicate `no_display` or `preset` entries as
/// [`OverlayState::Unknown`], reports [`OverlayState::Off`] for `no_display=1` with no active
/// preset (or explicit `preset=0`), and [`OverlayState::On`] for `preset=1..=4` when visible.
pub fn parse_mangohud_config(text: &str) -> OverlayState {
    parse_tokens(text.lines().map(|line| {
        let before_comment = line.split('#').next().unwrap_or("");
        before_comment.trim()
    }))
}

/// Parses comma-separated MangoHud options from the `MANGOHUD_CONFIG` environment variable.
pub fn parse_mangohud_env_config(text: &str) -> OverlayState {
    parse_tokens(text.split(',').map(str::trim))
}

fn parse_tokens<'a>(tokens: impl Iterator<Item = &'a str>) -> OverlayState {
    let mut visibility: Option<&'a str> = None;
    let mut preset: Option<&'a str> = None;

    for token in tokens {
        if token.is_empty() {
            continue;
        }
        let (key, value) = match token.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (token, None),
        };
        if key == "no_display" {
            if visibility.is_some() {
                return OverlayState::Unknown;
            }
            visibility = Some(value.unwrap_or("1"));
        } else if key == "preset" {
            let Some(val) = value else {
                return OverlayState::Unknown;
            };
            if preset.is_some() {
                return OverlayState::Unknown;
            }
            preset = Some(val);
        }
    }

    let hidden = visibility == Some("1");
    let shown = visibility.is_none() || visibility == Some("0");

    if hidden && matches!(preset, None | Some("0")) {
        return OverlayState::Off;
    }
    if preset == Some("0") && visibility.is_none() {
        return OverlayState::Off;
    }
    if shown
        && let Some(p) = preset
        && p.len() == 1
        && matches!(p.as_bytes()[0], b'1'..=b'4')
    {
        return OverlayState::On;
    }
    OverlayState::Unknown
}

/// Reads a small UTF-8 regular config file (at most 4096 bytes, non-empty, no NUL bytes).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn read_bounded_config(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CONFIG_BYTES as u64 {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() > MAX_CONFIG_BYTES || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Evaluates [`OverlayState`] from an injectable [`ProbeEnv`] and file reader.
pub fn detect_in(env: &ProbeEnv<'_>, read_file: impl Fn(&Path) -> Option<String>) -> OverlayState {
    if !env.steamos || !env.gamescope {
        return OverlayState::Unknown;
    }
    if let Some(path) = env.mangohud_configfile
        && !path.as_os_str().is_empty()
        && let Some(text) = read_file(path)
    {
        return parse_mangohud_config(&text);
    }
    if let Some(cfg) = env.mangohud_config.filter(|c| !c.trim().is_empty()) {
        let state = parse_mangohud_env_config(cfg);
        if state != OverlayState::Unknown {
            return state;
        }
    }
    // Outside Flatpak, SteamOS also exposes the active config at $XDG_RUNTIME_DIR/gamescope-stats/mangohud.config.
    // Inside Flatpak we intentionally do not grant xdg-run/gamescope-stats to avoid stale-symlink bwrap aborts.
    if !env.in_flatpak
        && (env.steam_use_mangoapp || env.gamescope_stats.is_some_and(|s| !s.is_empty()))
        && let Some(runtime_dir) = env.xdg_runtime_dir.filter(|d| !d.as_os_str().is_empty())
    {
        let fallback = runtime_dir.join("gamescope-stats").join("mangohud.config");
        if let Some(text) = read_file(&fallback) {
            return parse_mangohud_config(&text);
        }
    }
    OverlayState::Unknown
}

/// Returns the localized warning text only when VRR is active and Steam's Performance Overlay is
/// confirmed Off. Never alters VRR settings or blocks launching.
pub fn warning_for(vrr_active: bool, state: OverlayState) -> Option<String> {
    (vrr_active && state == OverlayState::Off).then(|| tr(OVERLAY_VRR_HINT_EN).to_owned())
}

#[cfg(target_os = "linux")]
fn is_steamos() -> bool {
    static STEAMOS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STEAMOS.get_or_init(|| {
        std::env::var("SteamOS").ok().as_deref() == Some("1")
            || std::fs::read_to_string("/run/host/os-release")
                .ok()
                .is_some_and(|text| is_steamos_os_release(&text))
            || std::fs::read_to_string("/etc/os-release")
                .ok()
                .is_some_and(|text| is_steamos_os_release(&text))
    })
}

#[cfg(target_os = "linux")]
fn is_flatpak() -> bool {
    static FLATPAK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLATPAK.get_or_init(|| Path::new("/.flatpak-info").exists())
}

/// Runs the live read-only SteamOS Gamescope Performance Overlay check for a VRR stream.
/// Returns `None` on non-Linux systems, when VRR is off, outside SteamOS Gamescope, or whenever
/// telemetry is unavailable or ambiguous.
pub fn live_vrr_overlay_warning(vrr_active: bool) -> Option<String> {
    if !vrr_active {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let gamescope = crate::handheld::gamescope();
        if !gamescope {
            return None;
        }
        let steamos = is_steamos();
        let config_file = std::env::var_os("MANGOHUD_CONFIGFILE").map(std::path::PathBuf::from);
        let config_env = std::env::var("MANGOHUD_CONFIG").ok();
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
        let gamescope_stats = std::env::var("GAMESCOPE_STATS").ok();
        let steam_use_mangoapp = std::env::var("STEAM_USE_MANGOAPP").ok().as_deref() == Some("1");
        let in_flatpak = is_flatpak();
        let env = ProbeEnv {
            steamos,
            gamescope,
            mangohud_configfile: config_file.as_deref(),
            mangohud_config: config_env.as_deref(),
            xdg_runtime_dir: runtime_dir.as_deref(),
            gamescope_stats: gamescope_stats.as_deref(),
            steam_use_mangoapp,
            in_flatpak,
        };
        let state = detect_in(&env, read_bounded_config);
        warning_for(vrr_active, state)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_steamos_os_release_cleanly() {
        assert!(is_steamos_os_release(
            "NAME=\"SteamOS\"\nID=steamos\nVERSION_ID=3.10.1\n"
        ));
        assert!(is_steamos_os_release("ID=\"steamos\"\n"));
        assert!(!is_steamos_os_release("ID=fedora\nID_LIKE=rhel\n"));
        assert!(!is_steamos_os_release("ID=bazzite\n"));
    }

    #[test]
    fn parses_mangohud_config_levels_and_rejects_ambiguity() {
        assert_eq!(parse_mangohud_config("no_display\n"), OverlayState::Off);
        assert_eq!(
            parse_mangohud_config("# SteamOS level 0\nno_display = 1\n"),
            OverlayState::Off
        );
        assert_eq!(
            parse_mangohud_config("no_display=1\npreset=0\n"),
            OverlayState::Off
        );
        assert_eq!(parse_mangohud_config("preset=0\n"), OverlayState::Off);
        for level in ["1", "2", "3", "4"] {
            assert_eq!(
                parse_mangohud_config(&format!("preset={level}\n")),
                OverlayState::On,
                "level {level}"
            );
            assert_eq!(
                parse_mangohud_config(&format!("no_display=0\npreset={level}\n")),
                OverlayState::On,
                "explicit visible level {level}"
            );
        }
        // Conflicting or duplicate keys stay Unknown so we never false-warn.
        assert_eq!(
            parse_mangohud_config("no_display=1\npreset=2\n"),
            OverlayState::Unknown
        );
        assert_eq!(
            parse_mangohud_config("no_display=1\nno_display=0\n"),
            OverlayState::Unknown
        );
        assert_eq!(
            parse_mangohud_config("preset=1\npreset=2\n"),
            OverlayState::Unknown
        );
        assert_eq!(parse_mangohud_config("preset=5\n"), OverlayState::Unknown);
        assert_eq!(
            parse_mangohud_config("fps_limit=60\n"),
            OverlayState::Unknown
        );
        assert_eq!(parse_mangohud_config(""), OverlayState::Unknown);
    }

    #[test]
    fn parses_mangohud_env_config_tokens() {
        assert_eq!(
            parse_mangohud_env_config("read_cfg,no_display"),
            OverlayState::Off
        );
        assert_eq!(
            parse_mangohud_env_config("read_cfg,preset=1"),
            OverlayState::On
        );
        assert_eq!(
            parse_mangohud_env_config("no_display=1,preset=3"),
            OverlayState::Unknown
        );
        assert_eq!(
            parse_mangohud_env_config("fps_limit=90"),
            OverlayState::Unknown
        );
    }

    #[test]
    fn detect_in_gates_on_steamos_gamescope_and_flatpak_safety() {
        let cfg_path = PathBuf::from("/tmp/mangohud.conf");
        let rt_dir = PathBuf::from("/run/user/1000");

        // SteamOS + Gamescope + level 0 config -> Off -> warning shown only when VRR active.
        let env = ProbeEnv {
            steamos: true,
            gamescope: true,
            mangohud_configfile: Some(&cfg_path),
            ..Default::default()
        };
        let state = detect_in(&env, |p| (p == cfg_path).then(|| "no_display\n".to_owned()));
        assert_eq!(state, OverlayState::Off);
        assert!(warning_for(true, state).is_some());
        assert!(warning_for(false, state).is_none());

        // Level 1 -> On -> no warning even with VRR active.
        let on = detect_in(&env, |p| (p == cfg_path).then(|| "preset=1\n".to_owned()));
        assert_eq!(on, OverlayState::On);
        assert!(warning_for(true, on).is_none());

        // Non-SteamOS or non-Gamescope -> Unknown -> no warning.
        let non_steamos = ProbeEnv {
            steamos: false,
            ..env.clone()
        };
        assert_eq!(
            detect_in(&non_steamos, |_| Some("no_display\n".to_owned())),
            OverlayState::Unknown
        );
        let non_gamescope = ProbeEnv {
            gamescope: false,
            ..env.clone()
        };
        assert_eq!(
            detect_in(&non_gamescope, |_| Some("no_display\n".to_owned())),
            OverlayState::Unknown
        );

        // Unreadable config file inside Flatpak falls back to MANGOHUD_CONFIG env var, never gamescope-stats.
        let flatpak_env = ProbeEnv {
            steamos: true,
            gamescope: true,
            mangohud_configfile: Some(&cfg_path),
            mangohud_config: Some("read_cfg,no_display"),
            xdg_runtime_dir: Some(&rt_dir),
            steam_use_mangoapp: true,
            in_flatpak: true,
            ..Default::default()
        };
        assert_eq!(detect_in(&flatpak_env, |_| None), OverlayState::Off);

        // Flatpak without MANGOHUD_CONFIG or readable MANGOHUD_CONFIGFILE does NOT probe gamescope-stats.
        let flatpak_no_env = ProbeEnv {
            mangohud_config: None,
            ..flatpak_env
        };
        assert_eq!(
            detect_in(&flatpak_no_env, |p| {
                p.ends_with("mangohud.config")
                    .then(|| "no_display\n".to_owned())
            }),
            OverlayState::Unknown
        );

        // Native (non-Flatpak) SteamOS falls back to $XDG_RUNTIME_DIR/gamescope-stats/mangohud.config.
        let native_env = ProbeEnv {
            in_flatpak: false,
            ..flatpak_no_env
        };
        assert_eq!(
            detect_in(&native_env, |p| {
                (p == rt_dir.join("gamescope-stats").join("mangohud.config"))
                    .then(|| "no_display=1\n".to_owned())
            }),
            OverlayState::Off
        );
    }
}
