//! Automatic mouse mode for Android (`NightjarInputJni.cursorMode*`): the shared
//! `nightjar_policy::cursor_mode::AutomaticMouse`, held by handle and driven from the UI thread
//! with primitive arguments only, like `CompositorWatch`'s per-frame calls.
//!
//! Positions are normalized like `0x5542` (`0..=65535` across the stream); a missing position
//! is -1. Decisions come back packed into one int ([`pack_decision`]).

use jni::JNIEnv;
use jni::objects::{JClass, JIntArray};
use jni::sys::{jboolean, jfloat, jint, jlong};
use nightjar_policy::cursor_mode::{
    AutomaticMouse, Decision, HostState, Mode, Source, echo_tolerance,
};

use super::{jbool, write_ints};
use crate::slab::MutexSlab;

static CURSOR_MODE_SLAB: MutexSlab<AutomaticMouse> = MutexSlab::new();

/// `0x5542` version 2 flags, as Java passes them on.
const VISIBLE: jint = 1;
const CLIPPED: jint = 2;
const COMPOSITED: jint = 4;

/// Decision bits: the mode (0 fallback, 1 absolute, 2 relative), the source shifted by 2
/// (0 fallback, 1 automatic, 2 locked), then whether the local cursor and the sprite are drawn.
pub(crate) const DRAWS_LOCAL_CURSOR: jint = 1 << 4;
pub(crate) const DRAWS_SPRITE: jint = 1 << 5;

fn mode_code(mode: Mode) -> jint {
    match mode {
        Mode::Fallback => 0,
        Mode::Absolute => 1,
        Mode::Relative => 2,
    }
}

fn mode_from(code: jint) -> Option<Mode> {
    match code {
        1 => Some(Mode::Absolute),
        2 => Some(Mode::Relative),
        _ => None,
    }
}

pub(crate) fn pack_decision(decision: Decision, local: bool, sprite: bool) -> jint {
    let source = match decision.source {
        Source::Fallback => 0,
        Source::Automatic => 1,
        Source::Locked => 2,
    };
    mode_code(decision.mode)
        | (source << 2)
        | if local { DRAWS_LOCAL_CURSOR } else { 0 }
        | if sprite { DRAWS_SPRITE } else { 0 }
}

fn packed(m: &AutomaticMouse) -> jint {
    pack_decision(m.decision(), m.draws_local_cursor(), m.draws_sprite())
}

/// A normalized point as one long (`x << 16 | y`, never negative), or -1.
pub(crate) fn pack_point(point: Option<(u16, u16)>) -> jlong {
    point.map_or(-1, |(x, y)| (jlong::from(x) << 16) | jlong::from(y))
}

fn norm(value: jint) -> u16 {
    value.clamp(0, 65535) as u16
}

/// The wire state as Java passes it on.
pub(crate) fn host_state(flags: jint, x: jint, y: jint, clip: [jint; 4]) -> HostState {
    HostState {
        visible: flags & VISIBLE != 0,
        composited: flags & COMPOSITED != 0,
        x_norm: norm(x),
        y_norm: norm(y),
        clip: (flags & CLIPPED != 0).then(|| clip.map(norm)),
    }
}

fn now(now_ms: jlong) -> u64 {
    now_ms.max(0) as u64
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeCreate(
    _: JNIEnv,
    _: JClass,
    width: jint,
    height: jint,
) -> jlong {
    CURSOR_MODE_SLAB.insert(AutomaticMouse::new((
        width.max(0) as u32,
        height.max(0) as u32,
    )))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeDestroy(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
) {
    let _ = CURSOR_MODE_SLAB.remove(handle);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeSetPicture(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    width: jint,
    height: jint,
) {
    CURSOR_MODE_SLAB.with(handle, |m| {
        m.set_picture((width.max(0) as u32, height.max(0) as u32))
    });
}

/// The host's cursor session ended: the player's own mode until the next state.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeUnavailable(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
) -> jint {
    CURSOR_MODE_SLAB
        .with(handle, |m| {
            m.set_unavailable(now(now_ms));
            packed(m)
        })
        .unwrap_or(0)
}

/// Applies a state: returns the point to move the local cursor to (`x << 16 | y`), or -1.
/// `local_x`/`local_y` is where the local cursor is, normalized, or -1 when it is not over the
/// picture; the tolerance comes from `cursorModeEchoTolerance`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeState(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
    flags: jint,
    x: jint,
    y: jint,
    clip_left: jint,
    clip_top: jint,
    clip_right: jint,
    clip_bottom: jint,
    local_x: jint,
    local_y: jint,
    tolerance: jlong,
) -> jlong {
    let state = host_state(flags, x, y, [clip_left, clip_top, clip_right, clip_bottom]);
    let local = (local_x >= 0 && local_y >= 0).then(|| (norm(local_x), norm(local_y)));
    let tolerance = (
        norm((tolerance >> 16) as jint),
        norm((tolerance & 0xFFFF) as jint),
    );
    CURSOR_MODE_SLAB
        .with(handle, |m| {
            pack_point(m.on_state(now(now_ms), state, local, tolerance))
        })
        .unwrap_or(-1)
}

/// Local mouse motion: true when the mode switched to relative before this motion is sent.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeLocalMotion(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
) -> jboolean {
    jbool(
        CURSOR_MODE_SLAB
            .with(handle, |m| m.on_local_motion(now(now_ms)))
            .unwrap_or(false),
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeNoteSent(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    x: jint,
    y: jint,
) {
    CURSOR_MODE_SLAB.with(handle, |m| m.note_sent(norm(x), norm(y)));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeButtonsHeld(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
    held: jboolean,
) -> jint {
    CURSOR_MODE_SLAB
        .with(handle, |m| {
            m.set_buttons_held(now(now_ms), held != 0);
            packed(m)
        })
        .unwrap_or(0)
}

/// The mouse mode hotkey: false while automatic mode is unavailable (the old toggle applies).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeFlipAndLock(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
) -> jboolean {
    jbool(
        CURSOR_MODE_SLAB
            .with(handle, |m| m.flip_and_lock(now(now_ms)).is_some())
            .unwrap_or(false),
    )
}

/// The lock hotkey: false while automatic mode is unavailable (the chord goes to the PC).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeToggleLock(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
) -> jboolean {
    jbool(
        CURSOR_MODE_SLAB
            .with(handle, |m| m.toggle_lock(now(now_ms)).is_some())
            .unwrap_or(false),
    )
}

/// The lock to carry into a reconnect: 0 none, 1 absolute, 2 relative.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeLocked(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
) -> jint {
    CURSOR_MODE_SLAB
        .with(handle, |m| m.locked().map_or(0, mode_code))
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeRestoreLock(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    locked: jint,
) {
    CURSOR_MODE_SLAB.with(handle, |m| m.restore_lock(mode_from(locked)));
}

/// Runs the policy at `now_ms` (when `cursorModeNextUpdate` falls due) and returns the
/// packed decision.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeUpdate(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
) -> jint {
    CURSOR_MODE_SLAB
        .with(handle, |m| {
            m.update(now(now_ms));
            packed(m)
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeDecision(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
) -> jint {
    CURSOR_MODE_SLAB.with(handle, |m| packed(m)).unwrap_or(0)
}

/// When `cursorModeUpdate` must run again without input, or -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeNextUpdate(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
) -> jlong {
    CURSOR_MODE_SLAB
        .with(handle, |m| {
            m.decision().next_update_ms.map_or(-1, |at| at as jlong)
        })
        .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeAwaitingRelative(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
) -> jboolean {
    jbool(
        CURSOR_MODE_SLAB
            .with(handle, |m| m.awaiting_relative(now(now_ms)))
            .unwrap_or(false),
    )
}

/// Where the local cursor goes on a return to absolute input (`x << 16 | y`), or -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeWarpTarget(
    _: JNIEnv,
    _: JClass,
    handle: jlong,
) -> jlong {
    CURSOR_MODE_SLAB
        .with(handle, |m| pack_point(m.warp_target()))
        .unwrap_or(-1)
}

/// Writes the confining rect (left, top, right, bottom, normalized and inclusive) into `out`
/// and returns true, or false when the local cursor is not confined.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeConfinement(
    mut env: JNIEnv,
    _: JClass,
    handle: jlong,
    now_ms: jlong,
    out: JIntArray,
) -> jboolean {
    let rect = CURSOR_MODE_SLAB
        .with(handle, |m| m.confinement(now(now_ms)))
        .flatten();
    if let Some(rect) = rect {
        write_ints(&mut env, &out, &rect.map(jint::from));
    }
    jbool(rect.is_some())
}

/// The echo tolerance (`x << 16 | y`, normalized) for a stream of `width` by `height` drawn
/// at `stream_pixels_per_view_pixel`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_cursorModeEchoTolerance(
    _: JNIEnv,
    _: JClass,
    width: jint,
    height: jint,
    stream_pixels_per_view_pixel: jfloat,
) -> jlong {
    let (x, y) = echo_tolerance(
        (width.max(0) as u32, height.max(0) as u32),
        f64::from(stream_pixels_per_view_pixel),
    );
    pack_point(Some((x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_pack_into_one_int() {
        let automatic = Decision {
            mode: Mode::Absolute,
            source: Source::Automatic,
            next_update_ms: None,
        };
        assert_eq!(
            pack_decision(automatic, true, false),
            1 | (1 << 2) | DRAWS_LOCAL_CURSOR
        );
        let locked = Decision {
            mode: Mode::Relative,
            source: Source::Locked,
            next_update_ms: Some(5),
        };
        assert_eq!(
            pack_decision(locked, false, true),
            2 | (2 << 2) | DRAWS_SPRITE
        );
        assert_eq!(pack_decision(Decision::FALLBACK, false, false), 0);
    }

    #[test]
    fn points_pack_and_absent_is_minus_one() {
        assert_eq!(pack_point(None), -1);
        assert_eq!(pack_point(Some((0, 0))), 0);
        assert_eq!(pack_point(Some((0x1234, 0xABCD))), 0x1234_ABCD);
        // The far corner is a real point, not "none".
        assert_eq!(pack_point(Some((0xFFFF, 0xFFFF))), 0xFFFF_FFFF);
    }

    #[test]
    fn wire_flags_become_a_host_state() {
        let clip = [1, 2, 3, 4];
        let s = host_state(VISIBLE | CLIPPED, 10, 20, clip);
        assert!(s.visible && !s.composited);
        assert_eq!((s.x_norm, s.y_norm, s.clip), (10, 20, Some([1, 2, 3, 4])));
        let s = host_state(COMPOSITED, -5, 70000, clip);
        assert!(!s.visible && s.composited);
        assert_eq!(
            (s.x_norm, s.y_norm, s.clip),
            (0, 65535, None),
            "clamped, no clip"
        );
        assert_eq!(mode_from(mode_code(Mode::Relative)), Some(Mode::Relative));
        assert_eq!(mode_from(0), None);
    }
}
