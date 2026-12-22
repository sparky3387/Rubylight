//! A launched game's window brought back when it is minimised or behind its store client (issue
//! #131). A game that switches an exclusive-fullscreen mode can be left minimised, or behind the
//! Steam window that started with it, until the user clicks it in the taskbar; for a minute after
//! its window is first seen, the host does that click itself, at most three times (`process.rs`).
//!
//! Off the stream's thread, from the housekeeping loop, and never holding `current_app` across
//! process enumeration, window enumeration, or foreground changes (`runtime.rs`). The raise and the
//! window reading follow the input desktop, so a host running as the service reaches the desktop of
//! the signed-in user.
use crate::process::{FocusSnapshot, store_client};
use crate::state::Shared;
use butterpollo_session::{
    launcher_prompt::{Window, launcher_of},
    steam::Process,
};
use butterpollo_win_graphics::foreground::ForegroundWindow;
use butterpollo_win_io::window_list::TopWindow;
use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

/// How often the game's window is looked at; every `launch_curtain::EVERY` while a curtain is up.
pub const EVERY: Duration = Duration::from_secs(2);

pub(crate) trait DesktopReader {
    fn session_processes(&mut self) -> anyhow::Result<Vec<Process>>;
    fn visible_windows(&mut self) -> Vec<TopWindow>;
    fn active_process(&mut self) -> Option<u32>;
    fn active_window(&mut self) -> Option<ForegroundWindow>;
    fn image_path(&mut self, pid: u32) -> Option<String>;
    fn secure_desktop_shown(&mut self) -> bool;
}

#[derive(Default)]
pub(crate) struct WinDesktop;

impl DesktopReader for WinDesktop {
    fn session_processes(&mut self) -> anyhow::Result<Vec<Process>> {
        crate::process::session_processes()
    }
    fn visible_windows(&mut self) -> Vec<TopWindow> {
        butterpollo_win_io::window_list::visible()
    }
    fn active_process(&mut self) -> Option<u32> {
        butterpollo_win_graphics::foreground::active_process()
    }
    fn active_window(&mut self) -> Option<ForegroundWindow> {
        butterpollo_win_graphics::foreground::active_window()
    }
    fn image_path(&mut self, pid: u32) -> Option<String> {
        butterpollo_win_io::process::image_path(pid)
    }
    fn secure_desktop_shown(&mut self) -> bool {
        butterpollo_win_io::input::secure_desktop_shown()
    }
}

/// Shared per-tick snapshot of session processes, visible top-level windows, foreground state,
/// and cached process image paths so `launcher_watch`, `launch_focus`, and `launch_curtain` do
/// not repeat OS enumerations on the same housekeeping tick.
#[derive(Default)]
pub(crate) struct DesktopSnapshot<R = WinDesktop> {
    reader: R,
    processes: Option<Option<Vec<Process>>>,
    visible_windows: Option<Vec<TopWindow>>,
    foreground_process: Option<Option<u32>>,
    foreground_window: Option<Option<ForegroundWindow>>,
    image_paths: HashMap<u32, Option<String>>,
}

impl<R: DesktopReader> DesktopSnapshot<R> {
    #[cfg(test)]
    pub(crate) fn with_reader(reader: R) -> Self {
        Self {
            reader,
            processes: None,
            visible_windows: None,
            foreground_process: None,
            foreground_window: None,
            image_paths: HashMap::new(),
        }
    }

    fn cached_image_path<'a>(
        reader: &mut R,
        cache: &'a mut HashMap<u32, Option<String>>,
        pid: u32,
    ) -> Option<&'a str> {
        cache
            .entry(pid)
            .or_insert_with(|| reader.image_path(pid))
            .as_deref()
    }

    pub(crate) fn candidate_pids(&mut self, focus: &FocusSnapshot) -> BTreeSet<u32> {
        let reader = &mut self.reader;
        self.processes
            .get_or_insert_with(|| reader.session_processes().ok())
            .as_deref()
            .map_or_else(BTreeSet::new, |procs| focus.candidates_in(procs))
    }

    pub(crate) fn game_windows(&mut self, pids: &BTreeSet<u32>) -> (Vec<(u32, bool)>, Option<u32>) {
        let reader = &mut self.reader;
        let visible = self
            .visible_windows
            .get_or_insert_with(|| reader.visible_windows());
        let windows = filter_visible_game_windows(visible, pids);
        let fg = *self
            .foreground_process
            .get_or_insert_with(|| reader.active_process());
        (windows, fg)
    }

    pub(crate) fn curtain_windows(
        &mut self,
        pids: &BTreeSet<u32>,
    ) -> (Vec<(u32, bool)>, Option<ForegroundWindow>) {
        let reader = &mut self.reader;
        let visible = self
            .visible_windows
            .get_or_insert_with(|| reader.visible_windows());
        let windows = filter_visible_game_windows(visible, pids);
        let fg = *self
            .foreground_window
            .get_or_insert_with(|| reader.active_window());
        (windows, fg)
    }

    pub(crate) fn is_store_client(&mut self, pid: u32) -> bool {
        Self::cached_image_path(&mut self.reader, &mut self.image_paths, pid)
            .is_some_and(is_store_client_path)
    }

    pub(crate) fn launcher_windows(&mut self) -> Vec<Window> {
        let reader = &mut self.reader;
        let image_paths = &mut self.image_paths;
        let visible = self
            .visible_windows
            .get_or_insert_with(|| reader.visible_windows());
        visible
            .iter()
            .filter_map(|window| {
                let path = Self::cached_image_path(reader, image_paths, window.pid)?;
                let program = path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
                launcher_of(&program)?;
                Some(Window {
                    process: program,
                    title: window.title.clone(),
                    foreground: window.foreground,
                })
            })
            .collect()
    }

    pub(crate) fn secure_desktop_shown(&mut self) -> bool {
        self.reader.secure_desktop_shown()
    }

    pub(crate) fn invalidate_windows(&mut self) {
        self.visible_windows = None;
        self.foreground_process = None;
        self.foreground_window = None;
    }
}

/// One look, from the housekeeping loop.
pub fn watch(h: &Shared) {
    let mut desktop: DesktopSnapshot = Default::default();
    watch_with(h, &mut desktop);
}

/// One look using a shared per-tick desktop snapshot.
pub(crate) fn watch_with<R: DesktopReader>(h: &Shared, desktop: &mut DesktopSnapshot<R>) {
    look_with(
        h,
        desktop,
        Instant::now(),
        |desktop, snapshot| desktop.candidate_pids(snapshot),
        |desktop, pids| desktop.game_windows(pids),
        |desktop, pid| desktop.is_store_client(pid),
        |desktop, pid| {
            let brought = butterpollo_win_io::lossless::focus_quietly(pid);
            desktop.invalidate_windows();
            brought
        },
    );
}

/// One look at `now`, keeping `current_app` released while enumerating processes, reading
/// windows, resolving process image paths, and bringing the chosen window back.
#[cfg(test)]
fn look(
    h: &Shared,
    now: Instant,
    pids_fn: impl FnOnce(&FocusSnapshot) -> BTreeSet<u32>,
    read: impl FnOnce(&BTreeSet<u32>) -> (Vec<(u32, bool)>, Option<u32>),
    store_client: impl Fn(u32) -> bool,
    mut bring_back: impl FnMut(u32) -> bool,
) {
    let mut ctx = ();
    look_with(
        h,
        &mut ctx,
        now,
        |(), snapshot| pids_fn(snapshot),
        |(), pids| read(pids),
        |(), pid| store_client(pid),
        |(), pid| bring_back(pid),
    );
}

fn look_with<Ctx>(
    h: &Shared,
    ctx: &mut Ctx,
    now: Instant,
    pids_fn: impl FnOnce(&mut Ctx, &FocusSnapshot) -> BTreeSet<u32>,
    read: impl FnOnce(&mut Ctx, &BTreeSet<u32>) -> (Vec<(u32, bool)>, Option<u32>),
    store_client: impl Fn(&mut Ctx, u32) -> bool,
    mut bring_back: impl FnMut(&mut Ctx, u32) -> bool,
) {
    let snapshot = {
        let Some(current) = h.try_current_app() else {
            return;
        };
        let Some(snapshot) = current.as_ref().and_then(|app| app.focus_snapshot(now)) else {
            return;
        };
        snapshot
    };
    let pids = pids_fn(ctx, &snapshot);
    let (windows, foreground) = if pids.is_empty() {
        (Vec::new(), None)
    } else {
        read(ctx, &pids)
    };
    let fg_is_store = foreground.is_some_and(|pid| store_client(ctx, pid));
    let action = {
        let Some(mut current) = h.try_current_app() else {
            return;
        };
        current.as_mut().and_then(|app| {
            app.bring_back_for(&snapshot.generation, now, windows, foreground, |_| {
                fg_is_store
            })
        })
    };
    if let Some((pid, app_name)) = action {
        let brought = bring_back(ctx, pid);
        tracing::info!(
            app = %app_name,
            pid,
            brought,
            "brought the launched game's window back to the front, as a click in the taskbar does"
        );
    }
}

fn filter_visible_game_windows(windows: &[TopWindow], pids: &BTreeSet<u32>) -> Vec<(u32, bool)> {
    windows
        .iter()
        .filter(|window| {
            !window.owned && !window.tool && !window.cloaked && pids.contains(&window.pid)
        })
        .map(|window| (window.pid, window.minimized))
        .collect()
}

/// Whether a process image path belongs to a store client or launcher (Steam, Epic, EA, Ubisoft,
/// Xbox): its window in front of the game's is what the game is brought back over.
fn is_store_client_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    store_client(name) || launcher_of(name).is_some()
}

/// Coverage verdict for the game's foreground window during a launch curtain look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForegroundSize {
    /// Foreground belongs to the expected game process and covers the monitor (or reports
    /// exclusive Direct3D fullscreen).
    Fullscreen,
    /// Foreground belongs to the expected game process and is a small splash/launcher or
    /// zero-area transient window (`< 85%` of the monitor).
    Small,
    /// Foreground disappeared or moved to a different process before its geometry matched;
    /// must never be treated as a stable fullscreen front look.
    Mismatch,
}

/// Classifies `snapshot` for `expected_pid` against `streamed_monitor_rect`, falling back to the
/// window's nearest monitor rect when DXGI could not resolve the streamed display.
pub(crate) fn classify_foreground(
    snapshot: Option<ForegroundWindow>,
    expected_pid: u32,
    streamed_monitor_rect: Option<[i32; 4]>,
) -> ForegroundSize {
    let Some(fg) = snapshot else {
        return ForegroundSize::Mismatch;
    };
    if fg.pid != expected_pid {
        return ForegroundSize::Mismatch;
    }
    if fg.exclusive_fullscreen {
        return ForegroundSize::Fullscreen;
    }
    let width = i64::from(fg.window_rect[2]).saturating_sub(i64::from(fg.window_rect[0]));
    let height = i64::from(fg.window_rect[3]).saturating_sub(i64::from(fg.window_rect[1]));
    if width <= 0 || height <= 0 {
        return ForegroundSize::Small;
    }
    let Some(monitor) = streamed_monitor_rect.or(fg.window_monitor_rect) else {
        return ForegroundSize::Fullscreen;
    };
    if butterpollo_session::launch_curtain::window_is_small(fg.window_rect, monitor) {
        ForegroundSize::Small
    } else {
        ForegroundSize::Fullscreen
    }
}

/// Classifies a single-read foreground `snapshot` for `expected_pid` on `display` (the primary
/// monitor when `display` is empty), resolving `display`'s monitor rectangle only when needed.
pub(crate) fn foreground_size(
    display: &str,
    snapshot: Option<ForegroundWindow>,
    expected_pid: u32,
) -> ForegroundSize {
    let monitor = snapshot
        .filter(|fg| {
            fg.pid == expected_pid
                && !fg.exclusive_fullscreen
                && fg.window_rect[2] > fg.window_rect[0]
                && fg.window_rect[3] > fg.window_rect[1]
        })
        .and_then(|_| butterpollo_win_graphics::foreground::display_rect(display));
    classify_foreground(snapshot, expected_pid, monitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::RunningApp;
    use crate::state::test_support::Fixture;
    use butterpollo_session::state::App;
    use std::collections::BTreeMap;

    fn launching_steam_app() -> RunningApp {
        let mut app = RunningApp::with_environment(&App::desktop(), BTreeMap::new()).unwrap();
        app.mark_launching();
        app.track_steam(r"C:\not-a-game");
        app
    }

    #[test]
    fn launch_focus_releases_current_app_during_os_calls() {
        let f = Fixture::new();
        *f.host.current_app.lock().unwrap() = Some(launching_steam_app());
        let mut brought_pid = None;
        look(
            &f.host,
            Instant::now(),
            |_snapshot| {
                assert!(
                    f.host.try_current_app().is_some(),
                    "candidate pid scan held current_app"
                );
                BTreeSet::from([30])
            },
            |pids| {
                assert!(
                    f.host.try_current_app().is_some(),
                    "window read held current_app"
                );
                assert_eq!(pids, &BTreeSet::from([30]));
                (vec![(30, false)], Some(99))
            },
            |pid| {
                assert!(
                    f.host.try_current_app().is_some(),
                    "store_client lookup held current_app"
                );
                pid == 99
            },
            |pid| {
                assert!(
                    f.host.try_current_app().is_some(),
                    "bring_back held current_app"
                );
                brought_pid = Some(pid);
                true
            },
        );
        assert_eq!(brought_pid, Some(30));
    }

    #[test]
    fn launch_focus_for_a_replaced_app_does_not_apply_to_its_successor() {
        let f = Fixture::new();
        *f.host.current_app.lock().unwrap() = Some(launching_steam_app());
        let mut brought = false;
        look(
            &f.host,
            Instant::now(),
            |_| BTreeSet::from([30]),
            |_| {
                *f.host.current_app.lock().unwrap() = Some(launching_steam_app());
                (vec![(30, true)], Some(99))
            },
            |pid| pid == 99,
            |_| {
                brought = true;
                true
            },
        );
        assert!(!brought, "must not bring back a replaced app");
        assert!(
            f.host
                .current_app
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .bring_back_open(Instant::now()),
            "successor keeps a clean focus window"
        );
    }

    #[test]
    fn classify_foreground_never_treats_pid_mismatch_or_missing_snapshot_as_fullscreen() {
        let monitor = [0, 0, 1920, 1080];
        let secondary = [1920, 0, 3840, 1080];
        let splash_rect = [560, 315, 1360, 765];

        // Missing foreground snapshot or shifted PID never fails open as fullscreen.
        assert_eq!(
            classify_foreground(None, 30, Some(monitor)),
            ForegroundSize::Mismatch
        );
        let shifted = ForegroundWindow {
            pid: 99,
            window_rect: monitor,
            window_monitor_rect: Some(monitor),
            exclusive_fullscreen: true,
        };
        assert_eq!(
            classify_foreground(Some(shifted), 30, Some(monitor)),
            ForegroundSize::Mismatch
        );

        // Exclusive D3D fullscreen always counts as Fullscreen even without monitor rects.
        let exclusive = ForegroundWindow {
            pid: 30,
            window_rect: [0, 0, 0, 0],
            window_monitor_rect: None,
            exclusive_fullscreen: true,
        };
        assert_eq!(
            classify_foreground(Some(exclusive), 30, None),
            ForegroundSize::Fullscreen
        );

        // Zero-area transient init window counts as Small even if no monitor rect was read.
        let zero_area = ForegroundWindow {
            pid: 30,
            window_rect: [0, 0, 0, 0],
            window_monitor_rect: None,
            exclusive_fullscreen: false,
        };
        assert_eq!(
            classify_foreground(Some(zero_area), 30, None),
            ForegroundSize::Small
        );

        // Small splash on primary monitor counts as Small, including via nearest-monitor fallback.
        let splash = ForegroundWindow {
            pid: 30,
            window_rect: splash_rect,
            window_monitor_rect: Some(monitor),
            exclusive_fullscreen: false,
        };
        assert_eq!(
            classify_foreground(Some(splash), 30, Some(monitor)),
            ForegroundSize::Small
        );
        assert_eq!(
            classify_foreground(Some(splash), 30, None),
            ForegroundSize::Small
        );

        // Normal fullscreen on primary or secondary monitor lifts immediately (also via fallback
        // or when monitor geometry is unavailable for a positive-area window).
        let fullscreen_secondary = ForegroundWindow {
            pid: 30,
            window_rect: secondary,
            window_monitor_rect: Some(secondary),
            exclusive_fullscreen: false,
        };
        assert_eq!(
            classify_foreground(Some(fullscreen_secondary), 30, Some(secondary)),
            ForegroundSize::Fullscreen
        );
        assert_eq!(
            classify_foreground(Some(fullscreen_secondary), 30, None),
            ForegroundSize::Fullscreen
        );
        let fullscreen_no_monitors = ForegroundWindow {
            pid: 30,
            window_rect: monitor,
            window_monitor_rect: None,
            exclusive_fullscreen: false,
        };
        assert_eq!(
            classify_foreground(Some(fullscreen_no_monitors), 30, None),
            ForegroundSize::Fullscreen
        );
    }

    #[test]
    fn shared_desktop_snapshot_deduplicates_scans_across_all_three_launch_watchers() {
        use std::cell::Cell;

        struct CountingReader {
            process_scans: Cell<usize>,
            window_scans: Cell<usize>,
            image_lookups: Cell<usize>,
        }

        impl DesktopReader for &CountingReader {
            fn session_processes(&mut self) -> anyhow::Result<Vec<Process>> {
                self.process_scans.set(self.process_scans.get() + 1);
                Ok(vec![
                    Process {
                        pid: 99,
                        parent: 0,
                        started: 1,
                        name: "steam.exe".into(),
                    },
                    Process {
                        pid: 30,
                        parent: 0,
                        started: 2,
                        name: "game.exe".into(),
                    },
                ])
            }

            fn visible_windows(&mut self) -> Vec<TopWindow> {
                self.window_scans.set(self.window_scans.get() + 1);
                vec![
                    TopWindow {
                        pid: 99,
                        title: "Updating".into(),
                        foreground: true,
                        minimized: false,
                        owned: false,
                        tool: false,
                        cloaked: false,
                    },
                    TopWindow {
                        pid: 30,
                        title: "MyGame".into(),
                        foreground: false,
                        minimized: false,
                        owned: false,
                        tool: false,
                        cloaked: false,
                    },
                ]
            }

            fn active_process(&mut self) -> Option<u32> {
                Some(30)
            }

            fn active_window(&mut self) -> Option<ForegroundWindow> {
                Some(ForegroundWindow {
                    pid: 30,
                    window_rect: [0, 0, 1920, 1080],
                    window_monitor_rect: Some([0, 0, 1920, 1080]),
                    exclusive_fullscreen: true,
                })
            }

            fn image_path(&mut self, pid: u32) -> Option<String> {
                self.image_lookups.set(self.image_lookups.get() + 1);
                match pid {
                    99 => Some(r"C:\Program Files (x86)\Steam\steam.exe".into()),
                    30 => Some(r"C:\Games\MyGame\game.exe".into()),
                    _ => None,
                }
            }

            fn secure_desktop_shown(&mut self) -> bool {
                false
            }
        }

        let f = Fixture::new();
        let mut steam_app = launching_steam_app();
        steam_app.owner = "owner".into();
        *f.host.current_app.lock().unwrap() = Some(steam_app);

        let reader = CountingReader {
            process_scans: Cell::new(0),
            window_scans: Cell::new(0),
            image_lookups: Cell::new(0),
        };
        let mut desktop = DesktopSnapshot::with_reader(&reader);
        crate::launcher_watch::watch_with(&f.host, &mut desktop);

        let mut app = RunningApp::with_environment(&App::desktop(), BTreeMap::new()).unwrap();
        app.owner = "owner".into();
        app.mark_launching();
        let check = app.observe_foreground(30, "game.exe").unwrap();
        app.finish_foreground(check, crate::process::ForegroundVerdict::Foreign(2));
        let generation = app.generation.clone();
        *f.host.current_app.lock().unwrap() = Some(app);
        f.host
            .curtain
            .begin_with_display("l1", "owner", generation, false, None);

        crate::launch_focus::watch_with(&f.host, &mut desktop);
        crate::launch_curtain::tick_with(&f.host, &mut desktop);

        assert_eq!(
            reader.process_scans.get(),
            1,
            "session processes must be enumerated at most once per tick"
        );
        assert_eq!(
            reader.window_scans.get(),
            1,
            "visible windows must be enumerated at most once when no bring_back occurs"
        );
        assert_eq!(
            reader.image_lookups.get(),
            2,
            "each visible PID's image path is looked up once and shared"
        );

        desktop.invalidate_windows();
        crate::launch_focus::watch_with(&f.host, &mut desktop);
        assert_eq!(
            reader.process_scans.get(),
            1,
            "window invalidation keeps cached processes and image paths"
        );
        assert_eq!(reader.window_scans.get(), 2);
        assert_eq!(reader.image_lookups.get(), 2);
    }
}
