//! Raises the sign-in screen before the first virtual controller plugs in at the lock screen.
//!
//! The sign-in screen's touch keyboard (TabTip, running as SYSTEM) starts when a gamepad
//! arrives, and settles at its start whether it serves the sign-in screen in full: only when
//! the sign-in screen (LogonUI) is in front at that moment does it watch for gamepad A there,
//! which is what brings up the gamepad PIN numpad. Started while the lock screen's curtain
//! (the clock and picture, LockApp on the normal desktop) is in front, it never does, and the
//! numpad never comes for that touch keyboard's whole life.
//!
//! So when a stream's first controller would plug in while the curtain shows, the host first
//! lifts the curtain with a Ctrl tap (it types nothing) and waits for the sign-in screen to
//! come to the front; the controller plugs in once it has, or after a few seconds regardless.

use std::time::{Duration, Instant};

/// How long the host waits for the sign-in screen after lifting the curtain.
const RAISE_TIMEOUT: Duration = Duration::from_secs(4);
/// How often the host looks while it waits.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// Time for the sign-in screen to settle in front before the controller arrives.
const SETTLE: Duration = Duration::from_millis(400);
/// After a try, the host does not try again for this long (a curtain that would not lift).
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// The sign-in screen's top-level window class.
const LOGON_WINDOW_CLASS: &str = "LogonUI Logon Window";
/// The curtain's process.
const CURTAIN_PROCESS: &str = "LockApp.exe";

/// What is in front where input goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Front {
    /// The lock screen's curtain on the normal desktop.
    Curtain,
    /// The sign-in screen on the secure desktop.
    SignIn,
    /// Anything else.
    Other,
}

/// What is in front, from the input desktop's name, the foreground window's top-level class
/// and its process's file name.
pub(super) fn front(
    input_desktop: Option<&str>,
    class: Option<&str>,
    process: Option<&str>,
) -> Front {
    match input_desktop {
        Some(desktop) if desktop.eq_ignore_ascii_case("Winlogon") => {
            if class == Some(LOGON_WINDOW_CLASS) {
                Front::SignIn
            } else {
                Front::Other
            }
        }
        Some(desktop) if desktop.eq_ignore_ascii_case("Default") => {
            if process.is_some_and(|p| p.eq_ignore_ascii_case(CURTAIN_PROCESS)) {
                Front::Curtain
            } else {
                Front::Other
            }
        }
        _ => Front::Other,
    }
}

/// When the host last lifted the curtain.
static LAST_TRY: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Whether a try is due now, given when the last one was.
pub(super) fn try_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= RETRY_AFTER)
}

/// Before the first controller plugs in: when the curtain is in front, lift it and wait for
/// the sign-in screen. Returns at once otherwise.
#[cfg(windows)]
pub(super) fn raise_sign_in_before_plug() {
    if look() != Front::Curtain {
        return;
    }
    {
        let mut last = LAST_TRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        if !try_due(*last, now) {
            return;
        }
        *last = Some(now);
    }
    let started = Instant::now();
    // VK_CONTROL: lifts the curtain and types nothing into the PIN box.
    let tapped = super::tap_key_on_input_desktop(0x11);
    while started.elapsed() < RAISE_TIMEOUT {
        std::thread::sleep(LOOK_EVERY);
        if look() == Front::SignIn {
            std::thread::sleep(SETTLE);
            tracing::info!(
                waited_ms = started.elapsed().as_millis() as u64,
                "lifted the lock screen's curtain before plugging in the controller, so the sign-in screen's touch keyboard starts with the sign-in screen in front and offers the gamepad PIN numpad"
            );
            return;
        }
    }
    tracing::warn!(
        tapped,
        "the lock screen's curtain did not give way to the sign-in screen; plugging in the controller anyway (the gamepad PIN numpad may not come until the next sign-in)"
    );
}

/// Whether the sign-in screen is in front where input goes now: a touch keyboard started now
/// serves it in full (the gamepad PIN numpad among it).
#[cfg(windows)]
pub(super) fn sign_in_in_front() -> bool {
    look() == Front::SignIn
}

/// What is in front where input goes now.
#[cfg(windows)]
fn look() -> Front {
    let desktop = super::input_desktop_name();
    let (class, process) = super::on_input_desktop(foreground_class_and_process);
    front(desktop.as_deref(), class.as_deref(), process.as_deref())
}

/// The foreground window's top-level class and its process's file name.
#[cfg(windows)]
fn foreground_class_and_process() -> (Option<String>, Option<String>) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    };
    // SAFETY: GetForegroundWindow has no preconditions; a null window is handled below.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return (None, None);
    }
    // SAFETY: `foreground` came from GetForegroundWindow; GetAncestor tolerates a window that
    // has since closed, and none of these calls sends a message.
    let root = unsafe { GetAncestor(foreground, GA_ROOT) };
    let root = if root.0.is_null() { foreground } else { root };
    let mut buffer = [0u16; 256];
    // SAFETY: `buffer` is a live, writable buffer of the length passed.
    let copied = unsafe { GetClassNameW(root, &mut buffer) };
    let class = (copied > 0).then(|| String::from_utf16_lossy(&buffer[..copied as usize]));
    let mut pid = 0;
    // SAFETY: `pid` is a live out-pointer.
    unsafe { GetWindowThreadProcessId(root, Some(&mut pid)) };
    let process = crate::process::image_path(pid).map(|path| {
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_owned()
    });
    (class, process)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curtain_is_lockapp_in_front_on_the_normal_desktop() {
        assert_eq!(
            front(
                Some("Default"),
                Some("Windows.UI.Core.CoreWindow"),
                Some("LockApp.exe")
            ),
            Front::Curtain
        );
        assert_eq!(
            front(Some("default"), None, Some("lockapp.exe")),
            Front::Curtain
        );
        assert_eq!(
            front(Some("Default"), Some("Shell_TrayWnd"), Some("explorer.exe")),
            Front::Other
        );
    }

    #[test]
    fn the_sign_in_screen_is_logonui_in_front_on_the_secure_desktop() {
        assert_eq!(
            front(
                Some("Winlogon"),
                Some(LOGON_WINDOW_CLASS),
                Some("LogonUI.exe")
            ),
            Front::SignIn
        );
        assert_eq!(
            front(
                Some("Winlogon"),
                Some("Credential Dialog Xaml Host"),
                Some("consent.exe")
            ),
            Front::Other
        );
        assert_eq!(front(None, Some(LOGON_WINDOW_CLASS), None), Front::Other);
    }

    #[test]
    fn a_try_waits_a_minute_after_the_last() {
        let now = Instant::now();
        assert!(try_due(None, now));
        assert!(!try_due(Some(now), now + Duration::from_secs(5)));
        assert!(try_due(Some(now), now + RETRY_AFTER));
    }
}
