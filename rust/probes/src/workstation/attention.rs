//! Passive, session-local observations around a pinned console confirmation.
//! Keep window identities and physical coordinates in memory only. A matching
//! pair observes foreground keyboard focus and a window under the cursor at
//! two instants. It cannot establish uninterrupted focus, mouse capture,
//! differing coordinates across sessions or delivery of any input. Nothing
//! here authorizes input or opens a device route.

#[derive(Clone, Copy, Debug)]
enum Refusal {
    Session,
    Desktop,
    Window,
    Changed,
    NoForeground,
    GuiUnavailable,
    NoFocus,
    FocusMismatch,
    CursorUnavailable,
    NoHit,
}

impl Refusal {
    fn code(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Desktop => "desktop",
            Self::Window => "window",
            Self::Changed => "changed",
            Self::NoForeground => "no_foreground",
            Self::GuiUnavailable => "gui_unavailable",
            Self::NoFocus => "no_focus",
            Self::FocusMismatch => "focus_mismatch",
            Self::CursorUnavailable => "cursor_unavailable",
            Self::NoHit => "no_hit",
        }
    }
}

/// Offline reports may contain arbitrary text. Accept only the fixed labels
/// that the requested observation can actually produce.
pub(super) fn valid_status(field: &str, status: &str) -> bool {
    use Refusal::*;
    let specific: &[Refusal] = match field {
        "focus" => &[NoForeground, GuiUnavailable, NoFocus, FocusMismatch],
        "pointer" => &[CursorUnavailable, NoHit],
        _ => return false,
    };
    status == "observed"
        || [Session, Desktop, Window, Changed]
            .iter()
            .chain(specific)
            .any(|reason| reason.code() == status)
}

#[cfg(any(windows, test))]
type Reading<T> = Result<T, Refusal>;

// No Debug or serialization on raw observations. A reused PID alone cannot
// identify a process across the two reads.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    handle: usize,
    thread: u32,
    pid: u32,
    created: u64,
}

#[cfg(any(windows, test))]
fn check_session(expected: u32, actual: Option<u32>) -> Reading<()> {
    if matches!(expected, 0 | u32::MAX) || actual != Some(expected) {
        return Err(Refusal::Session);
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn focus_pair(
    foreground: Window,
    focused: Window,
    active: usize,
    focus_root: usize,
    busy: bool,
) -> Reading<(Window, Window)> {
    if busy || active != foreground.handle || focus_root != foreground.handle {
        return Err(Refusal::FocusMismatch);
    }
    Ok((foreground, focused))
}

#[cfg(any(windows, test))]
pub(super) struct Sample {
    session: u32,
    focus: Reading<(Window, Window)>,
    pointer: Reading<(Window, i32, i32)>,
}

#[cfg(any(windows, test))]
impl Sample {
    fn read(
        session: u32,
        mut check: impl FnMut() -> Reading<()>,
        focus: impl FnOnce() -> Reading<(Window, Window)>,
        pointer: impl FnOnce() -> Reading<(Window, i32, i32)>,
    ) -> Self {
        let refused = |reason| Self {
            session,
            focus: Err(reason),
            pointer: Err(reason),
        };
        if let Err(reason) = check() {
            return refused(reason);
        }
        let focus = focus();
        let pointer = pointer();
        if let Err(reason) = check() {
            return refused(reason);
        }
        Self {
            session,
            focus,
            pointer,
        }
    }

    pub(super) fn finish(self, after: Self) -> serde_json::Value {
        fn status<T: PartialEq>(first: Reading<T>, second: Reading<T>) -> &'static str {
            match (first, second) {
                (Err(reason), _) | (_, Err(reason)) => reason.code(),
                (Ok(a), Ok(b)) if a == b => "observed",
                _ => Refusal::Changed.code(),
            }
        }
        let context = check_session(self.session, Some(after.session));
        serde_json::json!({
            "focus": status(context.and(self.focus), after.focus),
            "pointer": status(context.and(self.pointer), after.pointer),
            "isolation_verified": false,
        })
    }
}

#[cfg(windows)]
impl Sample {
    /// Call independently on each side, before and after the same challenge.
    /// The caller verifies the WTS pair, worker, account and logons.
    pub(super) fn capture(session: u32) -> Self {
        use butterpollo_win_io::{input::input_desktop_name, process};
        Self::read(
            session,
            || {
                check_session(session, process::current_session().ok())?;
                if super::endpoints::receives_input() != Some(true)
                    || !input_desktop_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case("Default"))
                {
                    return Err(Refusal::Desktop);
                }
                Ok(())
            },
            || live::focus(session),
            || live::pointer(session),
        )
    }
}

#[cfg(windows)]
mod live {
    use super::{Reading, Refusal, Window, check_session, focus_pair};
    use butterpollo_win_io::process;
    use windows::Win32::{
        Foundation::{HWND, POINT},
        UI::{
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::{
                GA_ROOT, GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE,
                GUITHREADINFO, GetAncestor, GetForegroundWindow, GetGUIThreadInfo,
                GetPhysicalCursorPos, GetWindowThreadProcessId, IsIconic, IsWindow,
                IsWindowVisible, WindowFromPhysicalPoint,
            },
        },
    };

    fn window(hwnd: HWND, session: u32) -> Reading<Window> {
        let mut pid = 0;
        // SAFETY: HWND is a borrowed value, and pid is a live writable local.
        // These queries inspect metadata without reading window text.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if thread == 0 || matches!(pid, 0 | u32::MAX) {
            return Err(Refusal::Window);
        }
        check_session(session, process::process_session(pid).ok())?;
        let created = process::creation_time(pid);
        // SAFETY: These state queries accept a window handle by value.
        let eligible = unsafe {
            IsWindow(Some(hwnd)).as_bool()
                && IsWindowVisible(hwnd).as_bool()
                && IsWindowEnabled(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
        };
        if created == 0 || !eligible {
            return Err(Refusal::Window);
        }
        Ok(Window {
            handle: hwnd.0 as usize,
            thread,
            pid,
            created,
        })
    }

    pub(super) fn focus(session: u32) -> Reading<(Window, Window)> {
        // SAFETY: Gets only the calling desktop's current foreground handle.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_invalid() {
            return Err(Refusal::NoForeground);
        }
        let foreground = window(hwnd, session)?;
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The structure is writable and sized for this call. Query
        // the foreground thread without attaching to its input queue.
        unsafe { GetGUIThreadInfo(foreground.thread, &mut gui) }
            .map_err(|_| Refusal::GuiUnavailable)?;
        if gui.hwndFocus.is_invalid() {
            return Err(Refusal::NoFocus);
        }
        let focused = window(gui.hwndFocus, session)?;
        // SAFETY: Both are read-only queries using borrowed window handles.
        let (root, current) =
            unsafe { (GetAncestor(gui.hwndFocus, GA_ROOT), GetForegroundWindow()) };
        if current != hwnd {
            return Err(Refusal::Changed);
        }
        let modes = GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE;
        focus_pair(
            foreground,
            focused,
            gui.hwndActive.0 as usize,
            root.0 as usize,
            !gui.hwndMenuOwner.is_invalid()
                || !gui.hwndMoveSize.is_invalid()
                || gui.flags.0 & modes.0 != 0,
        )
    }

    fn cursor() -> Reading<POINT> {
        let mut point = POINT::default();
        // SAFETY: The local POINT is writable for the duration of the query.
        unsafe { GetPhysicalCursorPos(&mut point) }.map_err(|_| Refusal::CursorUnavailable)?;
        Ok(point)
    }

    pub(super) fn pointer(session: u32) -> Reading<(Window, i32, i32)> {
        let point = cursor()?;
        // SAFETY: Read-only hit test with physical screen coordinates.
        let hit = unsafe { WindowFromPhysicalPoint(point) };
        if hit.is_invalid() {
            return Err(Refusal::NoHit);
        }
        let target = window(hit, session)?;
        if cursor()? != point {
            return Err(Refusal::Changed);
        }
        Ok((target, point.x, point.y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: u32 = 2345;
    const FOREGROUND: Window = Window {
        handle: 0x1122_3344,
        thread: 5678,
        pid: 9123,
        created: 987_654_321,
    };
    const FOCUSED: Window = Window {
        handle: 0x1122_3345,
        ..FOREGROUND
    };
    // The pointer can be over a completely different application.
    const HIT: Window = Window {
        handle: 0x1122_3346,
        pid: 9124,
        ..FOREGROUND
    };

    fn sample() -> Sample {
        Sample::read(
            SESSION,
            || check_session(SESSION, Some(SESSION)),
            || {
                focus_pair(
                    FOREGROUND,
                    FOCUSED,
                    FOREGROUND.handle,
                    FOREGROUND.handle,
                    false,
                )
            },
            || Ok((HIT, -1819, 4321)),
        )
    }

    #[test]
    fn local_details_never_leave_the_observation() {
        let report = sample().finish(sample());
        assert_eq!(
            report,
            json!({
                "focus": "observed", "pointer": "observed", "isolation_verified": false
            })
        );
        for field in ["focus", "pointer"] {
            for label in ["observed", "changed", "session", "desktop", "window"] {
                assert!(valid_status(field, label));
            }
            for label in ["", "observed ", "private text", "4321", "verified"] {
                assert!(!valid_status(field, label));
            }
        }
        assert!(!valid_status("other", "observed"));
        assert!(!valid_status("pointer", "no_foreground"));
        assert!(!valid_status("focus", "no_hit"));
    }

    #[test]
    fn session_or_desktop_loss_refuses_both_even_after_successful_reads() {
        for (expected, actual) in [
            (0, Some(0)),
            (u32::MAX, Some(u32::MAX)),
            (SESSION, None),
            (SESSION, Some(SESSION + 1)),
        ] {
            let before = Sample::read(
                expected,
                || check_session(expected, actual),
                || panic!("foreground read after session loss"),
                || panic!("cursor read after session loss"),
            );
            let report = before.finish(sample());
            assert_eq!(report["focus"], "session");
            assert_eq!(report["pointer"], "session");
        }
        let mut after = sample();
        after.session += 1;
        assert_eq!(sample().finish(after)["pointer"], "session");

        let mut started = false;
        let after = Sample::read(
            SESSION,
            || {
                if std::mem::replace(&mut started, true) {
                    Err(Refusal::Desktop)
                } else {
                    Ok(())
                }
            },
            || sample().focus,
            || sample().pointer,
        );
        assert_eq!(
            sample().finish(after),
            json!({
                "focus": "desktop", "pointer": "desktop", "isolation_verified": false
            })
        );
    }

    #[test]
    fn absent_or_ambiguous_focus_does_not_invent_an_input_target() {
        let root = FOREGROUND.handle;
        for (active, parent, busy) in [
            (0, root, false),
            (root, root + 1, false),
            (root, root, true),
        ] {
            let mut after = sample();
            after.focus = focus_pair(FOREGROUND, FOCUSED, active, parent, busy);
            assert_eq!(sample().finish(after)["focus"], "focus_mismatch");
        }
        for reason in [
            Refusal::NoForeground,
            Refusal::GuiUnavailable,
            Refusal::NoFocus,
        ] {
            let mut before = sample();
            before.focus = Err(reason);
            let report = before.finish(sample());
            assert_eq!(report["focus"], reason.code());
            assert!(valid_status("focus", reason.code()));
            assert_eq!(report["pointer"], "observed");
        }
        for reason in [Refusal::CursorUnavailable, Refusal::NoHit] {
            let mut after = sample();
            after.pointer = Err(reason);
            let report = sample().finish(after);
            assert_eq!(report["focus"], "observed");
            assert_eq!(report["pointer"], reason.code());
            assert!(valid_status("pointer", reason.code()));
        }
    }

    #[test]
    fn focus_and_pointer_drift_are_detected_independently() {
        for role in 0..3 {
            for replace in 0..4 {
                let mut after = sample();
                let target = match role {
                    0 => &mut after.focus.as_mut().unwrap().0,
                    1 => &mut after.focus.as_mut().unwrap().1,
                    _ => &mut after.pointer.as_mut().unwrap().0,
                };
                match replace {
                    0 => target.handle += 1,
                    1 => target.thread += 1,
                    2 => target.pid += 1,
                    _ => target.created += 1,
                }
                let report = sample().finish(after);
                assert_eq!(
                    report["focus"],
                    if role < 2 { "changed" } else { "observed" }
                );
                assert_eq!(
                    report["pointer"],
                    if role < 2 { "observed" } else { "changed" }
                );
            }
        }
        for point in [(HIT, -1818, 4321), (HIT, -1819, 4322)] {
            let mut after = sample();
            after.pointer = Ok(point);
            assert_eq!(
                sample().finish(after),
                json!({
                    "focus": "observed", "pointer": "changed", "isolation_verified": false
                })
            );
        }
    }
}
