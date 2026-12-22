//! Steam's injected overlay can stall X11 event processing after a long session
//! when it never sees the EGL presents (ValveSoftware/steam-for-linux#11446).
//! Gamescope provides the system overlay independently of this library.

use std::{
    ffi::{OsStr, OsString},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    process::Command,
};

const KEEP: &str = "NIGHTJAR_KEEP_STEAM_OVERLAY";
const RETRIED: &str = "NIGHTJAR_STEAM_OVERLAY_SKIPPED";

fn filtered(preload: &OsStr) -> Option<OsString> {
    let mut removed = false;
    let mut kept = Vec::new();
    for lib in preload
        .as_bytes()
        .split(|b| matches!(b, b' ' | b':'))
        .filter(|lib| !lib.is_empty())
    {
        if lib.rsplit(|b| *b == b'/').next() == Some(b"gameoverlayrenderer.so".as_slice()) {
            removed = true;
        } else {
            if !kept.is_empty() {
                kept.push(b':');
            }
            kept.extend_from_slice(lib);
        }
    }
    removed.then(|| OsString::from_vec(kept))
}

pub(super) fn prepare(notes: &mut Vec<String>) {
    if std::env::var_os(RETRIED).is_some() {
        // SAFETY: prepare_process_env runs before Nightjar starts any worker threads.
        unsafe { std::env::remove_var(RETRIED) };
        notes.push("nightjar: Gamescope: skipped Steam's injected X11 overlay to avoid long-session stalls (NIGHTJAR_KEEP_STEAM_OVERLAY=1 to keep it)".into());
        return;
    }
    if !super::handheld::gamescope()
        || std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty())
        || std::env::var_os("SDL_VIDEO_DRIVER").is_some_and(|driver| driver == "wayland")
        || std::env::var_os(KEEP).is_some_and(|v| v == "1")
    {
        return;
    }
    let Some(libs) = std::env::var_os("LD_PRELOAD").as_deref().and_then(filtered) else {
        return;
    };
    // Removing a variable cannot unload an already mapped library. Reopen this
    // exact executable once, preserving argv[0], the AppImage mount and all
    // other preload entries, including the Flatpak Gamescope C++ runtime.
    let mut args = std::env::args_os();
    let mut cmd = Command::new("/proc/self/exe");
    if let Some(name) = args.next() {
        cmd.arg0(name);
    }
    cmd.args(args).env(RETRIED, "1");
    if libs.is_empty() {
        cmd.env_remove("LD_PRELOAD");
    } else {
        cmd.env("LD_PRELOAD", libs);
    }
    let err = cmd.exec();
    notes.push(format!("nightjar: Gamescope: continuing with Steam's injected overlay because restart failed ({err})"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_steam_overlay_entries_are_removed() {
        assert_eq!(
            filtered(OsStr::new(
                "xgameoverlayrenderer.so:/a/gameoverlayrenderer.so.1"
            )),
            None
        );
        assert_eq!(
            filtered(OsStr::new("gameoverlayrenderer.so")),
            Some(OsString::new())
        );
        let raw = OsStr::from_bytes(
            b" /a/libstdc++.so.6:/32/gameoverlayrenderer.so  /64/gameoverlayrenderer.so:/x/\xff.so",
        );
        assert_eq!(
            filtered(raw).unwrap().as_bytes(),
            b"/a/libstdc++.so.6:/x/\xff.so"
        );
    }
}
