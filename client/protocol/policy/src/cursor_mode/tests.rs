//! Ported from Nonary/moonlight-qt#30's `tst_cursormodepolicy.cpp` (the [`Policy`] cases, one
//! test each), then Nightjar's own: echoes, following, the composited state, confinement and
//! locks through [`AutomaticMouse`].

use super::*;

const WIDTH: i64 = 1920;
const HEIGHT: i64 = 1080;

fn host(p: &mut Policy, visible: bool, clip: Option<(i64, i64)>) {
    p.set_host_state(true, visible, clip, (WIDTH, HEIGHT));
}

/// A policy that has seen the host's first state with the cursor visible.
fn ready_absolute() -> Policy {
    let mut p = Policy::default();
    host(&mut p, true, None);
    p.update(0);
    p
}

/// The host hides its cursor and the mouse moves: relative from that motion on.
fn ready_relative() -> Policy {
    let mut p = ready_absolute();
    host(&mut p, false, None);
    p.update(0);
    p.note_local_mouse_motion(0);
    p.update(0);
    p
}

#[test]
fn fallback_until_available() {
    let mut p = Policy::default();
    assert_eq!(p.update(0), Decision::FALLBACK, "no host state is fallback");
    assert!(
        !p.note_local_mouse_motion(0),
        "motion in fallback needs no update"
    );
    p.set_host_state(false, true, None, (WIDTH, HEIGHT));
    assert_eq!(p.update(10).mode, Mode::Fallback, "unavailable is fallback");
    // The first usable state applies at once, hidden included: no absolute input to keep.
    host(&mut p, false, None);
    let d = p.update(20);
    assert_eq!(
        (d.mode, d.source),
        (Mode::Relative, Source::Automatic),
        "first state hidden"
    );
    let mut q = Policy::default();
    host(&mut q, true, None);
    assert_eq!(q.update(20).mode, Mode::Absolute, "first state visible");
}

#[test]
fn relative_on_first_motion() {
    let mut p = ready_absolute();
    host(&mut p, false, None);
    let d = p.update(1000);
    assert_eq!(
        (d.mode, d.next_update_ms),
        (Mode::Absolute, None),
        "mouse still: nothing yet"
    );
    assert_eq!(
        p.update(9000).mode,
        Mode::Absolute,
        "however long the mouse stays still"
    );
    assert!(
        p.note_local_mouse_motion(9000),
        "the first motion asks for an update"
    );
    assert_eq!(
        p.update(9000).mode,
        Mode::Relative,
        "relative before that motion is sent"
    );
    assert!(
        !p.note_local_mouse_motion(9001),
        "in relative mode motion needs no update"
    );
    // Motion before the host hid its cursor doesn't count.
    let mut q = ready_absolute();
    assert!(
        !q.note_local_mouse_motion(500),
        "visible cursor: motion needs no update"
    );
    host(&mut q, false, None);
    assert_eq!(
        q.update(1000).mode,
        Mode::Absolute,
        "earlier motion doesn't switch"
    );
    // The cursor comes back before the mouse moves: nothing happened, nothing pending.
    let mut r = ready_absolute();
    host(&mut r, false, None);
    r.update(1000);
    host(&mut r, true, None);
    assert_eq!(r.update(1010).mode, Mode::Absolute, "still absolute");
    assert!(
        !r.note_local_mouse_motion(1020),
        "and motion needs no update"
    );
}

#[test]
fn awaiting_relative() {
    let mut p = ready_absolute();
    assert!(
        !p.awaiting_relative(0) && !p.host_wants_relative(0),
        "visible: nothing pending"
    );
    host(&mut p, false, None);
    p.update(100);
    assert!(
        p.awaiting_relative(100) && p.host_wants_relative(100),
        "hidden, mouse still"
    );
    p.note_local_mouse_motion(200);
    p.update(200);
    assert!(
        !p.awaiting_relative(200) && p.host_wants_relative(200),
        "relative now"
    );
    // A lock to absolute, or fallback, never awaits relative.
    let mut q = ready_absolute();
    q.lock(Mode::Absolute);
    host(&mut q, false, None);
    q.update(100);
    assert!(
        !q.awaiting_relative(100),
        "locked absolute doesn't await relative"
    );
    q.set_host_state(false, false, None, (WIDTH, HEIGHT));
    q.unlock();
    q.update(200);
    assert!(!q.awaiting_relative(200), "fallback doesn't await relative");
}

#[test]
fn absolute_immediately() {
    let mut p = ready_relative();
    host(&mut p, true, None);
    let d = p.update(1000);
    assert_eq!(
        (d.mode, d.next_update_ms),
        (Mode::Absolute, None),
        "visible again: absolute now"
    );
}

#[test]
fn follows_every_change() {
    // A cursor flashed for a single poll is followed both ways: there is no delay.
    let mut p = ready_relative();
    host(&mut p, true, None);
    assert_eq!(p.update(1000).mode, Mode::Absolute, "flash shown");
    host(&mut p, false, None);
    p.update(1005);
    assert!(p.note_local_mouse_motion(1006));
    assert_eq!(
        p.update(1006).mode,
        Mode::Relative,
        "flash hidden, next motion relative"
    );
    // Every hide with motion and every show switches once.
    let mut q = ready_absolute();
    let (mut switches, mut last) = (0, Mode::Absolute);
    for t in (100..5000).step_by(5) {
        host(&mut q, (t / 1000) % 2 == 0, None);
        q.update(t);
        if q.note_local_mouse_motion(t) {
            q.update(t);
        }
        let mode = q.update(t).mode;
        switches += usize::from(mode != last);
        last = mode;
    }
    assert_eq!(switches, 4, "two hides and two shows, four switches");
}

#[test]
fn held_button_defers_return_to_absolute() {
    // An MMO camera drag: the game may show its cursor before the button is released, and
    // switching back mid-drag would turn the rest of the drag into a jump.
    let mut p = ready_relative();
    p.set_mouse_buttons_held(true);
    host(&mut p, true, None);
    let d = p.update(1000);
    assert_eq!(
        (d.mode, d.next_update_ms),
        (Mode::Relative, None),
        "held: no return"
    );
    assert_eq!(
        p.update(5000).mode,
        Mode::Relative,
        "however long it is held"
    );
    p.set_mouse_buttons_held(false);
    assert_eq!(
        p.update(5001).mode,
        Mode::Absolute,
        "released: absolute at once"
    );
    // Entering relative mid-drag is what makes camera drags work, so it is not held.
    let mut q = ready_absolute();
    q.set_mouse_buttons_held(true);
    host(&mut q, false, None);
    q.update(1000);
    assert!(q.note_local_mouse_motion(1001));
    assert_eq!(
        q.update(1001).mode,
        Mode::Relative,
        "relative while a button is held"
    );
}

#[test]
fn clips() {
    // An RTS confining a visible cursor to its 800x600 window stays absolute.
    let mut p = ready_absolute();
    host(&mut p, true, Some((800, 600)));
    p.update(1000);
    assert!(!p.note_local_mouse_motion(1000));
    assert_eq!(
        p.update(5000).mode,
        Mode::Absolute,
        "large clip stays absolute"
    );
    // A visible cursor clipped to a tiny rect is locked.
    host(&mut p, true, Some((40, 40)));
    p.update(6000);
    assert!(p.note_local_mouse_motion(6001));
    assert_eq!(p.update(6001).mode, Mode::Relative, "tiny clip: relative");
    // Narrow in one dimension only is not a lock.
    let mut q = ready_absolute();
    host(&mut q, true, Some((1920, 20)));
    q.update(1000);
    assert!(!q.note_local_mouse_motion(1000));
    assert_eq!(
        q.update(5000).mode,
        Mode::Absolute,
        "tiny in one dimension stays absolute"
    );
    // A clip that misses the stream entirely (empty) is a lock.
    let mut r = ready_absolute();
    host(&mut r, true, Some((0, 0)));
    r.update(1000);
    assert!(r.note_local_mouse_motion(1001));
    assert_eq!(r.update(1001).mode, Mode::Relative, "empty clip: relative");
}

#[test]
fn clip_confinement() {
    // Only a visible cursor kept inside a large rect confines the local cursor.
    let mut p = ready_absolute();
    assert!(!p.clip_confines_cursor(0), "no clip, nothing to confine");
    host(&mut p, true, Some((800, 600)));
    assert!(p.clip_confines_cursor(0), "RTS window clip confines");
    // MSFS's right-drag hides the cursor and locks it to one pixel. Pinning the local cursor
    // there stopped all motion, so it never switched to relative.
    host(&mut p, true, Some((1, 1)));
    assert!(!p.clip_confines_cursor(0), "a lock doesn't confine");
    host(&mut p, false, Some((1, 1)));
    assert!(
        !p.clip_confines_cursor(0),
        "a hidden locked cursor doesn't confine"
    );
    host(&mut p, false, Some((800, 600)));
    assert!(
        !p.clip_confines_cursor(0),
        "a hidden cursor doesn't confine"
    );
    p.set_host_state(false, true, Some((800, 600)), (WIDTH, HEIGHT));
    assert!(!p.clip_confines_cursor(0), "nothing confines in fallback");
}

#[test]
fn recentring() {
    let mut p = ready_absolute();
    // The host keeps putting a visible cursor back at the centre.
    p.note_host_position(1000, 960, 540);
    p.note_host_position(1016, 961, 540);
    assert!(!p.note_local_mouse_motion(1016));
    assert_eq!(
        p.update(1016).next_update_ms,
        None,
        "two returns are not recentring"
    );
    p.note_host_position(1033, 960, 541);
    let d = p.update(1033);
    assert_eq!(
        (d.mode, d.next_update_ms),
        (Mode::Absolute, Some(1000 + RECENTRE_WINDOW_MS + 1)),
        "three returns: recentring until the oldest ages out"
    );
    assert!(p.note_local_mouse_motion(1040));
    assert_eq!(
        p.update(1040).mode,
        Mode::Relative,
        "re-centred cursor: relative on motion"
    );
    let d = p.update(1100);
    assert_eq!(
        (d.mode, d.next_update_ms),
        (Mode::Relative, Some(1000 + RECENTRE_WINDOW_MS + 1)),
        "timer for the recentring to expire"
    );
    assert_eq!(
        p.update(1000 + RECENTRE_WINDOW_MS + 1).mode,
        Mode::Absolute,
        "free again: absolute at once"
    );
    // Reports that wander (a cursor moving slowly) are not recentring.
    let mut q = ready_absolute();
    for i in 0..10 {
        q.note_host_position(1000 + i * 20, 900 + i as i64 * 6, 500);
    }
    assert!(!q.note_local_mouse_motion(1200));
    assert_eq!(
        q.update(1200).next_update_ms,
        None,
        "slow movement is not recentring"
    );
}

#[test]
fn locks() {
    let mut p = ready_absolute();
    p.lock(Mode::Relative);
    let d = p.update(10);
    assert_eq!(
        (d.mode, d.source, d.next_update_ms),
        (Mode::Relative, Source::Locked, None)
    );
    host(&mut p, true, None);
    assert_eq!(
        p.update(5000).mode,
        Mode::Relative,
        "a lock ignores the host"
    );
    // Automatic mode becoming unavailable still falls back; the lock resumes after.
    p.set_host_state(false, true, None, (WIDTH, HEIGHT));
    assert_eq!(
        p.update(6000).mode,
        Mode::Fallback,
        "fallback overrides a lock"
    );
    host(&mut p, true, None);
    assert_eq!(p.update(7000).mode, Mode::Relative, "the lock resumes");
    p.unlock();
    let d = p.update(7001);
    assert_eq!(
        (d.mode, d.source),
        (Mode::Absolute, Source::Automatic),
        "unlocked: the host's mode"
    );
    // Locked absolute while the host hides its cursor: motion never switches.
    let mut q = ready_absolute();
    q.lock(Mode::Absolute);
    host(&mut q, false, None);
    q.update(1000);
    assert!(!q.note_local_mouse_motion(1001));
    assert_eq!(
        q.update(1001).mode,
        Mode::Absolute,
        "locked absolute ignores motion"
    );
}

#[test]
fn long_clocks() {
    // The reference wrapped 32-bit ticks; Nightjar's clocks are 64-bit, so a late start is
    // just a large number.
    let start = u64::from(u32::MAX) + 5;
    let mut p = ready_absolute();
    for i in 0..3 {
        p.note_host_position(start + i * 8, 960, 540);
    }
    let d = p.update(start + 16);
    assert_eq!(d.next_update_ms, Some(start + RECENTRE_WINDOW_MS + 1));
    assert!(p.note_local_mouse_motion(start + 20));
    assert_eq!(p.update(start + 20).mode, Mode::Relative);
    assert_eq!(
        p.update(start + RECENTRE_WINDOW_MS).mode,
        Mode::Relative,
        "not expired yet"
    );
    assert_eq!(
        p.update(start + RECENTRE_WINDOW_MS + 1).mode,
        Mode::Absolute,
        "expired"
    );
}

// ---- Nightjar: echoes ----

const TOL: (u16, u16) = (100, 100);

#[test]
fn echoes_in_flight_are_not_moves() {
    let mut e = Echoes::default();
    for x in [1000, 2000, 3000, 4000] {
        e.note_sent(x, 500);
    }
    // The local cursor is at 4000 while the host still reports 2000: an echo, acknowledged with
    // the entry before it.
    assert_eq!(
        e.classify((2010, 505), Some((4000, 500)), TOL),
        Classified::Echo
    );
    assert_eq!(e.len(), 2);
    assert_eq!(
        e.classify((1000, 500), Some((4000, 500)), TOL),
        Classified::HostMove,
        "dropped"
    );
    // Caught up: in sync, and nothing up to the match is kept.
    let mut e = Echoes::default();
    for x in [1000, 2000, 3000, 4000] {
        e.note_sent(x, 500);
    }
    assert_eq!(
        e.classify((4000, 500), Some((4000, 500)), TOL),
        Classified::InSync
    );
    assert!(e.is_empty());
    // Somewhere the client never sent, away from the local cursor: the host moved it.
    assert_eq!(
        e.classify((9000, 9000), Some((4000, 500)), TOL),
        Classified::HostMove
    );
    // No local cursor over the picture and nothing in flight: every report is a move.
    assert_eq!(
        Echoes::default().classify((5, 5), None, TOL),
        Classified::HostMove
    );
}

/// Once the host has reported a position the client sent, that position coming back is the
/// host's own move: a game re-centring onto a spot the client passed through is still heard,
/// also while the client keeps sending one position, as at a window edge.
#[test]
fn an_acknowledged_position_that_comes_back_is_a_move() {
    let mut e = Echoes::default();
    e.note_sent(1000, 500);
    assert_eq!(
        e.classify((1000, 500), Some((1000, 500)), TOL),
        Classified::InSync
    );
    e.note_sent(3000, 500);
    assert_eq!(
        e.classify((1000, 500), Some((3000, 500)), TOL),
        Classified::HostMove
    );
    e.note_sent(3000, 500);
    assert_eq!(
        e.classify((1000, 500), Some((3000, 500)), TOL),
        Classified::HostMove
    );
}

#[test]
fn echo_history_is_bounded_by_count_not_time() {
    let mut e = Echoes::default();
    for x in 0..(ECHO_HISTORY as u16 + 10) {
        e.note_sent(x * 10, 0);
    }
    assert_eq!(e.len(), ECHO_HISTORY);
    // A repeat of the newest position is not a new entry.
    e.note_sent((ECHO_HISTORY as u16 + 9) * 10, 0);
    assert_eq!(e.len(), ECHO_HISTORY);
}

#[test]
fn echo_tolerance_covers_rounding_and_window_units() {
    // 1080p in a full-size window: 0.25 % of 1920 is 4.8 px, about 164 units across 1919 px.
    let (tx, ty) = echo_tolerance((1920, 1080), 1.0);
    assert_eq!(tx, (4.8f64 * 65535.0 / 1919.0).ceil() as u16);
    assert_eq!(ty, (4.8f64 * 65535.0 / 1079.0).ceil() as u16);
    // A small window or macOS points: 1.5 window units of 3 stream pixels each win.
    let (tx, _) = echo_tolerance((1920, 1080), 3.0);
    assert_eq!(tx, (4.5f64.max(4.8) * 65535.0 / 1919.0).ceil() as u16);
    let (tx, _) = echo_tolerance((1920, 1080), 4.0);
    assert_eq!(tx, (6.0f64 * 65535.0 / 1919.0).ceil() as u16);
    // A tiny picture: 3 pixels at least.
    let (tx, _) = echo_tolerance((320, 240), 0.5);
    assert_eq!(tx, (3.0f64 * 65535.0 / 319.0).ceil() as u16);
    // Degenerate sizes don't divide by zero.
    assert_eq!(echo_tolerance((0, 1), 1.0), (65535, 65535));
}

#[test]
fn normalized_positions_map_to_stream_pixels() {
    assert_eq!(to_pixels(0, 1920), 0);
    assert_eq!(to_pixels(65535, 1920), 1919);
    assert_eq!(to_pixels(32768, 1921), 960);
    assert_eq!(to_pixels(65535, 0), 0);
}

// ---- Nightjar: AutomaticMouse ----

const PICTURE: (u32, u32) = (1920, 1080);

fn visible(x: u16, y: u16) -> HostState {
    HostState {
        visible: true,
        composited: false,
        x_norm: x,
        y_norm: y,
        clip: None,
    }
}

fn hidden() -> HostState {
    HostState {
        visible: false,
        ..visible(0, 0)
    }
}

/// Automatic mode that has seen a visible cursor at the centre, with the local cursor there.
fn automatic() -> AutomaticMouse {
    let mut m = AutomaticMouse::new(PICTURE);
    assert_eq!(
        m.decision(),
        Decision::FALLBACK,
        "fallback until the host's first state"
    );
    m.on_state(0, visible(32768, 32768), None, TOL);
    assert_eq!(m.decision().mode, Mode::Absolute);
    m
}

#[test]
fn the_clients_own_positions_are_not_followed() {
    let mut m = automatic();
    // The player moves; the host echoes positions a round trip behind.
    for x in [33000, 34000, 35000] {
        m.note_sent(x, 32768);
    }
    let local = Some((35000, 32768));
    assert_eq!(
        m.on_state(10, visible(33000, 32768), local, TOL),
        None,
        "echo"
    );
    assert_eq!(
        m.on_state(20, visible(34000, 32768), local, TOL),
        None,
        "echo"
    );
    assert_eq!(
        m.on_state(30, visible(35000, 32768), local, TOL),
        None,
        "in sync"
    );
    // A game puts its cursor somewhere else: followed.
    assert_eq!(
        m.on_state(40, visible(10000, 10000), local, TOL),
        Some((10000, 10000))
    );
    // And echoes from before that move are gone with it.
    assert_eq!(
        m.on_state(50, visible(34000, 32768), Some((10000, 10000)), TOL),
        Some((34000, 32768)),
        "a position from before a followed move is the host's truth now"
    );
}

/// Taking the mouse back after the stream lost focus: the client sends where its pointer is
/// before the PC's first state, which still has the PC's cursor where it was. Neither that state
/// nor the echoes of what the client sent around it are moves to follow, even when the pointer
/// moves on before they come back.
#[test]
fn positions_sent_before_the_first_state_are_echoes() {
    let mut m = automatic();
    m.set_unavailable(10);
    m.note_sent(20000, 20000);
    assert_eq!(
        m.on_state(20, visible(50000, 30000), Some((20000, 20000)), TOL),
        None,
        "the first state is where the PC's cursor was"
    );
    assert_eq!(m.decision().mode, Mode::Absolute);
    m.note_sent(21000, 20000);
    let local = Some((21000, 20000));
    assert_eq!(
        m.on_state(30, visible(20000, 20000), local, TOL),
        None,
        "a position sent before the first state is an echo"
    );
    assert_eq!(
        m.on_state(40, visible(21000, 20000), local, TOL),
        None,
        "in sync"
    );
}

#[test]
fn the_controller_mouse_is_followed_and_never_switches() {
    // The controller mouse sends relative packets: the host cursor moves with no client
    // positions behind it, so the local cursor follows it.
    let mut m = automatic();
    let mut local = (32768, 32768);
    for step in 1..=5 {
        let next = (32768 + step * 500, 32768);
        assert_eq!(
            m.on_state(step as u64 * 16, visible(next.0, next.1), Some(local), TOL),
            Some(next)
        );
        local = next;
    }
    assert_eq!(m.decision().mode, Mode::Absolute);
}

#[test]
fn controller_mouse_follows_one_pixel_steps_at_4k_without_recentre_capture() {
    let picture = (3840, 2160);
    let follow_tol = controller_follow_tolerance(picture);
    let to_norm = |px: u32, extent: u32| {
        ((u64::from(px) * 65535 + u64::from(extent - 1) / 2) / u64::from(extent - 1)) as u16
    };
    for density in [2.0_f64, 2.65_f64] {
        let echo_tol = echo_tolerance(picture, density);
        let mut m = AutomaticMouse::new(picture);
        let mut local = (to_norm(1920, picture.0), to_norm(1080, picture.1));
        m.on_state(0, visible(local.0, local.1), Some(local), echo_tol);
        // 1-pixel increments stay well under echo_tolerance (~9.6 px at 4K) yet must still be
        // followed immediately without tripping game recentring detection.
        for step in 1..=12u32 {
            let next = (to_norm(1920 + step, picture.0), local.1);
            assert_eq!(
                m.on_controller_mouse_state(
                    u64::from(step) * 8,
                    visible(next.0, next.1),
                    Some(local),
                    echo_tol,
                    follow_tol,
                ),
                Some(next),
                "step={step} density={density}"
            );
            local = next;
            assert!(!m.awaiting_relative(u64::from(step) * 8));
        }
        assert_eq!(m.decision().mode, Mode::Absolute);
    }
}

/// A game that keeps its visible cursor on one spot and puts it back after every move: the host
/// reports that spot again after each move it injects. Those reports are host moves, also when
/// the client's own first move landed on that spot and the host acknowledged it, so the next
/// motion captures, and the mouse stays captured while they keep coming. Once the mouse stops
/// they stop, and the re-centring runs out.
#[test]
fn a_cursor_put_back_on_one_spot_captures_while_the_mouse_moves() {
    let mut m = automatic();
    let centre = visible(32768, 32768);
    // The client's first small move lands on the centre, and the host reports it there.
    m.note_sent(32768, 32768);
    assert_eq!(
        m.on_state(990, centre, Some((32768, 32768)), TOL),
        None,
        "in sync"
    );
    // Absolute input: the local cursor moves on, and the PC's cursor comes back to the centre.
    m.note_sent(33168, 32768);
    assert_eq!(
        m.on_state(1000, centre, Some((33168, 32768)), TOL),
        Some((32768, 32768)),
        "the local cursor follows the PC's back"
    );
    m.note_sent(33168, 32768);
    assert_eq!(
        m.on_state(1016, centre, Some((33168, 32768)), TOL),
        Some((32768, 32768))
    );
    assert!(
        !m.awaiting_relative(1016),
        "two returns are not re-centring"
    );
    m.note_sent(33168, 32768);
    assert_eq!(m.on_state(1032, centre, Some((33168, 32768)), TOL), None);
    assert!(
        m.awaiting_relative(1032),
        "three returns to one spot: re-centring"
    );
    assert!(m.on_local_motion(1040), "the next motion captures");
    assert_eq!(m.decision().mode, Mode::Relative);
    // Relative input: the reports keep coming while the mouse moves.
    let mut now = 1040;
    for _ in 0..40 {
        now += 16;
        m.on_state(now, centre, None, TOL);
        assert_eq!(m.update(now).mode, Mode::Relative, "at {now}");
    }
    // The mouse stops, and so do the reports.
    assert_eq!(m.update(now + RECENTRE_WINDOW_MS + 1).mode, Mode::Absolute);
}

#[test]
fn a_hide_switches_on_the_first_local_motion_and_returns_with_a_warp() {
    let mut m = automatic();
    m.on_state(100, hidden(), Some((32768, 32768)), TOL);
    assert_eq!(
        m.decision().mode,
        Mode::Absolute,
        "nothing until the mouse moves"
    );
    assert!(m.awaiting_relative(100));
    assert!(
        !m.draws_local_cursor(),
        "the PC hid it, so the local cursor hides at once"
    );
    assert!(
        m.on_local_motion(150),
        "the first motion switches before it is sent"
    );
    assert_eq!(m.decision().mode, Mode::Relative);
    assert!(!m.on_local_motion(151));
    // Positions the client queued in absolute mode no longer count in relative mode.
    m.note_sent(1, 1);
    // The game shows its cursor again where it chose: absolute at once, warp there.
    assert_eq!(m.on_state(400, visible(5000, 6000), None, TOL), None);
    assert_eq!(m.decision().mode, Mode::Absolute);
    assert_eq!(m.warp_target(), Some((5000, 6000)));
    assert!(m.draws_local_cursor());
}

#[test]
fn warps_are_not_followed_while_a_switch_is_pending() {
    // A lock with a visible cursor (tiny clip): the warp's own motion would trigger the switch
    // and send the warp distance to the game.
    let mut m = automatic();
    let locked = HostState {
        clip: Some([32768, 32768, 32768, 32768]),
        ..visible(32768, 32768)
    };
    m.on_state(10, locked, Some((32768, 32768)), TOL);
    assert!(m.awaiting_relative(10));
    assert_eq!(
        m.on_state(
            20,
            HostState {
                x_norm: 20000,
                ..locked
            },
            Some((32768, 32768)),
            TOL
        ),
        None
    );
}

#[test]
fn composited_holds_the_mode_and_hides_the_local_cursor() {
    let mut m = automatic();
    let composited = HostState {
        composited: true,
        ..visible(40000, 40000)
    };
    assert_eq!(
        m.on_state(10, composited, Some((32768, 32768)), TOL),
        None,
        "not a host move"
    );
    assert_eq!(m.decision().mode, Mode::Absolute);
    assert!(!m.draws_local_cursor(), "the video shows it");
    // Relative stays relative too, and draws no sprite over the video's cursor.
    let mut r = automatic();
    r.on_state(10, hidden(), None, TOL);
    r.on_local_motion(11);
    r.on_state(
        20,
        HostState {
            visible: false,
            composited: true,
            ..composited
        },
        None,
        TOL,
    );
    assert_eq!(r.decision().mode, Mode::Relative);
    assert!(!r.draws_sprite());
}

#[test]
fn a_visible_cursor_in_relative_mode_is_drawn_as_a_sprite() {
    // The return waits for a held button; the PC's cursor must not vanish meanwhile.
    let mut m = automatic();
    m.on_state(10, hidden(), None, TOL);
    m.on_local_motion(11);
    m.set_buttons_held(12, true);
    m.on_state(20, visible(100, 200), None, TOL);
    assert_eq!(m.decision().mode, Mode::Relative, "held");
    assert!(m.draws_sprite() && !m.draws_local_cursor());
    assert_eq!(
        m.set_buttons_held(30, false).mode,
        Mode::Absolute,
        "released: absolute"
    );
    assert_eq!(m.warp_target(), Some((100, 200)));
}

#[test]
fn only_a_visible_free_cursor_is_confined() {
    let mut m = automatic();
    let rts = [10000, 10000, 50000, 50000];
    m.on_state(
        10,
        HostState {
            clip: Some(rts),
            ..visible(30000, 30000)
        },
        Some((30000, 30000)),
        TOL,
    );
    assert_eq!(m.confinement(10), Some(rts));
    m.on_state(
        20,
        HostState {
            clip: Some(rts),
            ..hidden()
        },
        Some((30000, 30000)),
        TOL,
    );
    assert_eq!(m.confinement(20), None, "hidden");
    let lock = [30000, 30000, 30010, 30010];
    m.on_state(
        30,
        HostState {
            clip: Some(lock),
            ..visible(30000, 30000)
        },
        Some((30000, 30000)),
        TOL,
    );
    assert_eq!(m.confinement(30), None, "a lock");
}

#[test]
fn hotkeys_lock_and_unlock() {
    let mut m = automatic();
    assert_eq!(
        m.flip_and_lock(10),
        Some(Mode::Relative),
        "M: the other mode, locked"
    );
    assert_eq!(m.decision().source, Source::Locked);
    m.on_state(20, visible(1, 1), None, TOL);
    assert_eq!(
        m.decision().mode,
        Mode::Relative,
        "the lock ignores the host"
    );
    assert_eq!(
        m.flip_and_lock(30),
        Some(Mode::Absolute),
        "M again: back, still locked"
    );
    let d = m.toggle_lock(40).unwrap();
    assert_eq!(
        (d.mode, d.source),
        (Mode::Absolute, Source::Automatic),
        "A: automatic again"
    );
    let d = m.toggle_lock(50).unwrap();
    assert_eq!(
        (d.mode, d.source),
        (Mode::Absolute, Source::Locked),
        "A: locks the current mode"
    );
    // Unavailable: the hotkeys keep their old meanings, and the lock is kept for later.
    m.set_unavailable(60);
    assert_eq!(m.flip_and_lock(61), None);
    assert_eq!(m.toggle_lock(61), None);
    assert_eq!(m.locked(), Some(Mode::Absolute));
    // A reconnect of the same stream carries the lock.
    let mut next = AutomaticMouse::new(PICTURE);
    next.restore_lock(m.locked());
    next.on_state(70, hidden(), None, TOL);
    assert_eq!(
        next.decision(),
        Decision {
            mode: Mode::Absolute,
            source: Source::Locked,
            next_update_ms: None
        }
    );
}

#[test]
fn clip_sizes_are_measured_in_stream_pixels() {
    // 31x31 px is under the 32 px floor on 1080p, so it is a lock; 100x100 is not.
    let mut m = automatic();
    let span = |px: u32, extent: u32| (u64::from(px) * 65535 / u64::from(extent - 1)) as u16;
    let small = [0, 0, span(30, 1920), span(30, 1080)];
    m.on_state(
        10,
        HostState {
            clip: Some(small),
            ..visible(0, 0)
        },
        Some((0, 0)),
        TOL,
    );
    assert!(m.host_wants_relative(10));
    let large = [0, 0, span(192, 1920), span(108, 1080)];
    m.on_state(
        20,
        HostState {
            clip: Some(large),
            ..visible(0, 0)
        },
        Some((0, 0)),
        TOL,
    );
    assert!(
        !m.host_wants_relative(20),
        "10 % of the picture on both sides is not a lock"
    );
}

#[test]
fn controller_follow_suppresses_delayed_physical_mouse_echoes() {
    let mut m = automatic();
    let follow_tol = controller_follow_tolerance((3840, 2160));
    let echo_tol = echo_tolerance((3840, 2160), 2.0);
    // Physical mouse moves from 10000 -> 10500; client notes 10000 as sent.
    m.note_sent(10000, 10000);
    // Delayed echo of 10000 arrives while local cursor is already at 10500: must not warp back.
    assert_eq!(
        m.on_controller_mouse_state(
            50,
            visible(10000, 10000),
            Some((10500, 10000)),
            echo_tol,
            follow_tol
        ),
        None,
        "delayed physical-mouse echo must be suppressed instead of warping backward"
    );
    // Genuine 1-pixel controller step (not in sent echoes) still follows smoothly.
    let one_px = (65535u32 / 3839) as u16 + 1;
    assert_eq!(
        m.on_controller_mouse_state(
            60,
            visible(10500 + one_px, 10000),
            Some((10500, 10000)),
            echo_tol,
            follow_tol
        ),
        Some((10500 + one_px, 10000)),
        "controller-driven 1 px move still follows"
    );

    // Coalesced echo: physical mouse moved 10460 -> 10500 (local already at 10500), then a
    // 1 px controller nudge moves the host to 10500 + one_px BEFORE 10500 was separately ACKed.
    // Because 10500 + one_px is still within 4K echo_tol (~164 units) of 10500, it must NOT be
    // swallowed once local already reached the latest sent physical position.
    let mut coalesced = automatic();
    coalesced.note_sent(10460, 10000);
    coalesced.note_sent(10500, 10000);
    assert_eq!(
        coalesced.on_controller_mouse_state(
            70,
            visible(10500 + one_px, 10000),
            Some((10500, 10000)),
            echo_tol,
            follow_tol,
        ),
        Some((10500 + one_px, 10000)),
        "coalesced physical ACK + 1 px controller nudge must not be swallowed"
    );

    // Conversely, if a delayed earlier step (10460) arrives while local is at 10500 (even though
    // 10460 is within 4K echo_tol of 10500), it is closer to the earlier entry 10460 and MUST
    // still be suppressed rather than warping the pointer backward.
    let mut delayed_close = automatic();
    delayed_close.note_sent(10460, 10000);
    delayed_close.note_sent(10500, 10000);
    assert_eq!(
        delayed_close.on_controller_mouse_state(
            80,
            visible(10460, 10000),
            Some((10500, 10000)),
            echo_tol,
            follow_tol,
        ),
        None,
        "delayed earlier physical step within echo_tol must still be suppressed"
    );
}
