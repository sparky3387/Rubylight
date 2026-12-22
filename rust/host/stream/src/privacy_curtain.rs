//! Host runtime coordinator for physical monitor privacy curtains.
//!
//! Bridges the pure state machine (`butterpollo_session::privacy_curtain::CurtainState`),
//! WIC poster image decoding (`butterpollo_win_graphics::image::decode_bgra`), and Win32
//! `WDA_EXCLUDEFROMCAPTURE` curtain windows (`butterpollo_win_display::privacy_curtain`).
//!
//! Lock discipline: never drop [`CurtainHandle`] while holding the internal mutex, because
//! `CurtainHandle::drop` joins the curtain thread whose emergency-dismiss callback also
//! locks the mutex.

use butterpollo_config::config::{Config, PrivacyCurtainMode};
use butterpollo_session::privacy_curtain::{
    CurtainState, DesiredCurtain, Journal, MAX_IMAGE_DIMENSION, validate_image_file,
};
use butterpollo_win_display::privacy_curtain::{CurtainHandle, CurtainSpec, PosterBitmap};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// Live snapshot reported to the Web Console and Native API.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CurtainSnapshot {
    pub mode: PrivacyCurtainMode,
    pub active: bool,
    pub emergency_dismissed: bool,
    pub can_toggle: bool,
    pub monitors_covered: u32,
}

type Key = (PrivacyCurtainMode, Option<String>, Option<String>);

trait Backend: Send + Sync {
    fn raise(
        &self,
        desired: &DesiredCurtain,
        on_emergency: Arc<dyn Fn() + Send + Sync>,
    ) -> anyhow::Result<ActiveCurtain>;
}

enum ActiveCurtain {
    Win32(CurtainHandle),
    #[cfg(test)]
    Fake(FakeCurtain),
}

#[cfg(test)]
struct FakeCurtain {
    monitors: u32,
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(test)]
impl Drop for FakeCurtain {
    fn drop(&mut self) {
        if let Some(cb) = self.on_drop.take() {
            cb();
        }
    }
}

impl ActiveCurtain {
    fn monitors_covered(&self) -> u32 {
        match self {
            Self::Win32(h) => h.monitors_covered(),
            #[cfg(test)]
            Self::Fake(f) => f.monitors,
        }
    }
}

struct Win32Backend;

impl Backend for Win32Backend {
    fn raise(
        &self,
        desired: &DesiredCurtain,
        on_emergency: Arc<dyn Fn() + Send + Sync>,
    ) -> anyhow::Result<ActiveCurtain> {
        let poster = if desired.mode == PrivacyCurtainMode::Poster {
            load_poster(desired.image_path.as_deref())
        } else {
            None
        };
        let handle = CurtainHandle::show(
            CurtainSpec {
                mode: desired.mode,
                captured_output: desired.captured_output.clone(),
                poster,
            },
            move || on_emergency(),
        )?;
        Ok(ActiveCurtain::Win32(handle))
    }
}

fn load_poster(raw: Option<&str>) -> Option<PosterBitmap> {
    let raw = raw?;
    let path = match validate_image_file(raw) {
        Ok(Some(path)) => path,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, "privacy poster image rejected; falling back to built-in dark poster");
            return None;
        }
    };
    match butterpollo_win_graphics::image::decode_bgra(&path, MAX_IMAGE_DIMENSION) {
        Ok((width, height, bgra)) => Some(PosterBitmap {
            width,
            height,
            bgra,
        }),
        Err(error) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "privacy poster image could not be decoded; falling back to built-in dark poster"
            );
            None
        }
    }
}

struct Inner {
    state: CurtainState,
    active_key: Option<Key>,
    handle: Option<ActiveCurtain>,
    /// Monotonic generation bumped on every handle replacement or emergency dismiss so a
    /// stale curtain thread callback can never clear a newer curtain's active state.
    generation: u64,
}

/// Host-owned coordinator for physical monitor privacy curtains across concurrent streams.
pub struct PrivacyCurtain {
    inner: Arc<Mutex<Inner>>,
    /// Serializes `apply_desired` so at most one Win32 curtain thread (and its global
    /// `Ctrl+Alt+Esc` emergency hotkey) ever exists at a time. Never acquired by
    /// `emergency_dismiss`, `on_emergency`, or `snapshot`.
    apply_lock: Arc<Mutex<()>>,
    backend: Arc<dyn Backend>,
}

impl Default for PrivacyCurtain {
    fn default() -> Self {
        Self::with_backend(Arc::new(Win32Backend))
    }
}

impl PrivacyCurtain {
    fn with_backend(backend: Arc<dyn Backend>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                state: CurtainState::default(),
                active_key: None,
                handle: None,
                generation: 0,
            })),
            apply_lock: Arc::new(Mutex::new(())),
            backend,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Startup crash recovery: clear any stale journal left by an earlier crashed host process.
    /// Windows already destroyed the dead process's curtain HWNDs immediately upon exit.
    pub fn recover_on_startup(profile_dir: &Path) {
        if let Some(journal) = Journal::read(profile_dir) {
            tracing::info!(
                mode = ?journal.mode,
                sessions = journal.active_sessions,
                "cleared stale privacy curtain journal after previous host exit"
            );
            let _ = Journal::clear(profile_dir);
        }
    }

    /// Register a stream with the privacy curtain coordinator and return an RAII guard that
    /// removes the stream and tears down the curtain automatically when dropped.
    pub fn begin_stream(
        &self,
        session_id: String,
        config: &Config,
        captured_output: Option<String>,
        profile_dir: &Path,
    ) -> StreamCurtainGuard {
        let mode = config.privacy_curtain_mode();
        let image_path = config.get("privacy_curtain_image", "").to_owned();
        let desired = {
            let mut inner = self.lock();
            inner
                .state
                .begin_stream(session_id.clone(), mode, image_path, captured_output)
        };
        self.apply_desired(&desired, profile_dir);
        StreamCurtainGuard {
            coordinator: self.clone_handle(),
            session_id,
            profile_dir: profile_dir.to_path_buf(),
        }
    }

    /// Live mode toggle (`off` / `blank` / `poster`) for active streams.
    pub fn set_mode(&self, mode: PrivacyCurtainMode, profile_dir: &Path) -> CurtainSnapshot {
        let desired = {
            let mut inner = self.lock();
            inner.state.set_override(mode)
        };
        self.apply_desired(&desired, profile_dir);
        self.snapshot(true)
    }

    /// Fail-safe emergency dismiss (`Ctrl+Alt+Esc`, display restore hotkey, or console button).
    pub fn emergency_dismiss(&self, profile_dir: &Path) {
        let (was_active, old_handle) = {
            let mut inner = self.lock();
            let (was_active, _) = inner.state.emergency_dismiss();
            inner.generation = inner.generation.wrapping_add(1);
            inner.active_key = None;
            (was_active, inner.handle.take())
        };
        drop(old_handle);
        let _ = Journal::clear(profile_dir);
        if was_active {
            tracing::info!("physical monitor privacy curtain dismissed");
        }
    }

    /// Current status snapshot for Web Console or Native API.
    pub fn snapshot(&self, can_toggle: bool) -> CurtainSnapshot {
        let inner = self.lock();
        let desired = inner.state.desired();
        let raw_covered = inner
            .handle
            .as_ref()
            .map_or(0, ActiveCurtain::monitors_covered);
        let active = desired.active && raw_covered > 0;
        let monitors_covered = if active { raw_covered } else { 0 };
        CurtainSnapshot {
            mode: if desired.active {
                desired.mode
            } else {
                PrivacyCurtainMode::Off
            },
            active,
            emergency_dismissed: desired.emergency_dismissed,
            can_toggle: can_toggle && inner.state.active_session_count() > 0,
            monitors_covered,
        }
    }

    fn end_stream(&self, session_id: &str, profile_dir: &Path) {
        let desired = {
            let mut inner = self.lock();
            inner.state.end_stream(session_id)
        };
        self.apply_desired(&desired, profile_dir);
    }

    fn clone_handle(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            apply_lock: Arc::clone(&self.apply_lock),
            backend: Arc::clone(&self.backend),
        }
    }

    fn apply_desired(&self, _hint: &DesiredCurtain, profile_dir: &Path) {
        let _applying = self
            .apply_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            let (desired, key, raise_gen, old) = {
                let mut inner = self.lock();
                let latest = inner.state.desired();
                if !latest.active {
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.active_key = None;
                    let old = inner.handle.take();
                    drop(inner);
                    drop(old);
                    let _ = Journal::clear(profile_dir);
                    return;
                }
                let latest_key: Key = (
                    latest.mode,
                    latest.image_path.clone(),
                    latest.captured_output.clone(),
                );
                if inner.active_key.as_ref() == Some(&latest_key) && inner.handle.is_some() {
                    return;
                }
                inner.generation = inner.generation.wrapping_add(1);
                let raise_gen = inner.generation;
                inner.active_key = None;
                let old = inner.handle.take();
                (latest, latest_key, raise_gen, old)
            };
            // Drop previous window handle outside `self.inner` before spawning the replacement
            // so the previous Win32 thread unregisters `Ctrl+Alt+Esc` before the new one registers it.
            drop(old);

            let inner_weak = Arc::downgrade(&self.inner);
            let dismiss_dir = profile_dir.to_path_buf();
            let on_emergency: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Some(inner_arc) = inner_weak.upgrade() {
                    let mut inner = inner_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    if inner.generation != raise_gen {
                        return;
                    }
                    let _ = inner.state.emergency_dismiss();
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.active_key = None;
                    // Do not take/drop handle here — we are executing on the curtain thread itself.
                }
                let _ = Journal::clear(&dismiss_dir);
            });

            match self.backend.raise(&desired, on_emergency) {
                Ok(handle) => {
                    let covered = handle.monitors_covered();
                    let mut installed = false;
                    let mut retry = false;
                    let (replaced, discard) = {
                        let mut inner = self.lock();
                        let latest = inner.state.desired();
                        let latest_key: Key = (
                            latest.mode,
                            latest.image_path.clone(),
                            latest.captured_output.clone(),
                        );
                        if inner.generation == raise_gen
                            && latest.active
                            && latest_key == key
                            && covered > 0
                        {
                            let count = inner.state.active_session_count();
                            inner.active_key = Some(key);
                            let replaced = inner.handle.replace(handle);
                            installed = true;
                            let now_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |d| d.as_millis() as u64);
                            let _ = Journal {
                                mode: latest.mode,
                                active_sessions: count,
                                updated_at_ms: now_ms,
                            }
                            .write(profile_dir);
                            (replaced, None)
                        } else {
                            // Desired state changed while raising: discard this handle and
                            // reconcile to the latest state if another active key is wanted.
                            retry = latest.active && latest_key != key;
                            (None, Some(handle))
                        }
                    };
                    drop(replaced);
                    drop(discard);
                    if installed {
                        tracing::info!(
                            mode = ?desired.mode,
                            monitors_covered = covered,
                            "physical monitor privacy curtain active"
                        );
                    }
                    if !retry {
                        return;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "could not raise physical monitor privacy curtain");
                    let _ = Journal::clear(profile_dir);
                    return;
                }
            }
        }
    }
}

/// RAII stream lease for the physical monitor privacy curtain.
pub struct StreamCurtainGuard {
    coordinator: PrivacyCurtain,
    session_id: String,
    profile_dir: PathBuf,
}

impl Drop for StreamCurtainGuard {
    fn drop(&mut self) {
        self.coordinator
            .end_stream(&self.session_id, &self.profile_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeBackend {
        raises: AtomicUsize,
        monitors: u32,
        last_emergency: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    }

    impl Backend for FakeBackend {
        fn raise(
            &self,
            _desired: &DesiredCurtain,
            on_emergency: Arc<dyn Fn() + Send + Sync>,
        ) -> anyhow::Result<ActiveCurtain> {
            self.raises.fetch_add(1, Ordering::SeqCst);
            *self.last_emergency.lock().unwrap() = Some(on_emergency);
            Ok(ActiveCurtain::Fake(FakeCurtain {
                monitors: self.monitors,
                on_drop: None,
            }))
        }
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "rubylight-privacy-curtain-{tag}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn guard_raises_curtain_writes_journal_and_tears_down_on_drop() {
        let dir = TempDir::new("guard");
        let backend = Arc::new(FakeBackend {
            raises: AtomicUsize::new(0),
            monitors: 2,
            last_emergency: Mutex::new(None),
        });
        let curtain = PrivacyCurtain::with_backend(backend.clone());
        let config = Config::parse("privacy_curtain_mode = blank\n").unwrap();

        {
            let _guard = curtain.begin_stream("s1".into(), &config, None, dir.path());
            let snap = curtain.snapshot(true);
            assert!(snap.active);
            assert_eq!(snap.mode, PrivacyCurtainMode::Blank);
            assert_eq!(snap.monitors_covered, 2);
            assert!(Journal::read(dir.path()).is_some());
        }

        // Guard dropped -> torn down and journal cleared.
        let snap = curtain.snapshot(true);
        assert!(!snap.active);
        assert_eq!(snap.mode, PrivacyCurtainMode::Off);
        assert_eq!(snap.monitors_covered, 0);
        assert!(Journal::read(dir.path()).is_none());
        assert_eq!(backend.raises.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn emergency_dismiss_and_live_toggle_work_safely() {
        let dir = TempDir::new("dismiss");
        let backend = Arc::new(FakeBackend {
            raises: AtomicUsize::new(0),
            monitors: 1,
            last_emergency: Mutex::new(None),
        });
        let curtain = PrivacyCurtain::with_backend(backend.clone());
        let config = Config::parse("privacy_curtain_mode = blank\n").unwrap();
        let _guard = curtain.begin_stream("s1".into(), &config, None, dir.path());

        // Simulate local emergency callback firing from the curtain thread (handle still in slot).
        let cb = backend.last_emergency.lock().unwrap().clone().unwrap();
        cb();
        let snap = curtain.snapshot(true);
        assert!(!snap.active);
        assert!(snap.emergency_dismissed);
        assert_eq!(snap.monitors_covered, 0);
        assert!(Journal::read(dir.path()).is_none());

        let snap = curtain.set_mode(PrivacyCurtainMode::Poster, dir.path());
        assert!(snap.active);
        assert_eq!(snap.mode, PrivacyCurtainMode::Poster);
        assert_eq!(snap.monitors_covered, 1);
        assert!(!snap.emergency_dismissed);
        assert!(Journal::read(dir.path()).is_some());

        curtain.emergency_dismiss(dir.path());
        let snap = curtain.snapshot(true);
        assert!(!snap.active);
        assert!(snap.emergency_dismissed);
        assert_eq!(snap.monitors_covered, 0);
        assert!(Journal::read(dir.path()).is_none());
    }

    #[test]
    fn overlapping_apply_drops_replaced_handle_outside_lock_and_checks_full_key() {
        let dir = TempDir::new("overlap");
        let entered = Arc::new(std::sync::Barrier::new(2));
        let proceed = Arc::new(std::sync::Barrier::new(2));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let dropped_outside_lock = Arc::new(std::sync::atomic::AtomicBool::new(false));
        type CallbackLog = Arc<Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>>;
        let inner_slot: Arc<Mutex<Option<Arc<Mutex<Inner>>>>> = Arc::new(Mutex::new(None));
        let callbacks: CallbackLog = Arc::new(Mutex::new(vec![]));

        struct SerializingBackend {
            calls: AtomicUsize,
            entered: Arc<std::sync::Barrier>,
            proceed: Arc<std::sync::Barrier>,
            in_flight: Arc<AtomicUsize>,
            max_in_flight: Arc<AtomicUsize>,
            inner_slot: Arc<Mutex<Option<Arc<Mutex<Inner>>>>>,
            dropped_outside_lock: Arc<std::sync::atomic::AtomicBool>,
            callbacks: CallbackLog,
        }

        impl Backend for SerializingBackend {
            fn raise(
                &self,
                _desired: &DesiredCurtain,
                on_emergency: Arc<dyn Fn() + Send + Sync>,
            ) -> anyhow::Result<ActiveCurtain> {
                let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(active, Ordering::SeqCst);
                self.callbacks.lock().unwrap().push(on_emergency);
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Pause the first raise while a second thread changes mode; `apply_lock`
                    // guarantees the second raise waits until this one finishes and drops first.
                    self.entered.wait();
                    self.proceed.wait();
                }
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                let inner_arc = self.inner_slot.lock().unwrap().clone().unwrap();
                let flag = Arc::clone(&self.dropped_outside_lock);
                Ok(ActiveCurtain::Fake(FakeCurtain {
                    monitors: (n + 1) as u32,
                    on_drop: Some(Box::new(move || {
                        // Must not deadlock / fail try_lock when replaced.
                        let _guard = inner_arc
                            .try_lock()
                            .expect("replaced curtain handle must drop outside self.inner");
                        flag.store(true, Ordering::SeqCst);
                    })),
                }))
            }
        }

        let backend = Arc::new(SerializingBackend {
            calls: AtomicUsize::new(0),
            entered: Arc::clone(&entered),
            proceed: Arc::clone(&proceed),
            in_flight: Arc::clone(&in_flight),
            max_in_flight: Arc::clone(&max_in_flight),
            inner_slot: Arc::clone(&inner_slot),
            dropped_outside_lock: Arc::clone(&dropped_outside_lock),
            callbacks: Arc::clone(&callbacks),
        });
        let curtain = PrivacyCurtain::with_backend(backend);
        *inner_slot.lock().unwrap() = Some(Arc::clone(&curtain.inner));
        let config = Config::parse("privacy_curtain_mode = blank\n").unwrap();

        let c1 = curtain.clone_handle();
        let d1 = dir.path().to_path_buf();
        let cfg1 = config.clone();
        let t1 = std::thread::spawn(move || c1.begin_stream("s1".into(), &cfg1, None, &d1));

        entered.wait();
        // Concurrent live mode toggle while t1 is raising: updates state immediately, then
        // serializes behind apply_lock until t1 completes.
        let c2 = curtain.clone_handle();
        let d2 = dir.path().to_path_buf();
        let t2 = std::thread::spawn(move || c2.set_mode(PrivacyCurtainMode::Poster, &d2));
        // Let t2 enter state update before releasing t1.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while curtain.lock().state.desired().mode != PrivacyCurtainMode::Poster
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        proceed.wait();
        let _g1 = t1.join().unwrap();
        let snap = t2.join().unwrap();

        assert_eq!(
            max_in_flight.load(Ordering::SeqCst),
            1,
            "at most one curtain raise may execute concurrently"
        );
        assert!(dropped_outside_lock.load(Ordering::SeqCst));
        assert!(snap.active);
        assert_eq!(snap.mode, PrivacyCurtainMode::Poster);

        // A stale emergency callback from the superseded curtain must not clobber the live one.
        let stale_cb = callbacks.lock().unwrap()[0].clone();
        stale_cb();
        assert!(curtain.snapshot(true).active);
        assert!(!curtain.snapshot(true).emergency_dismissed);

        // Stale desired key with a different captured_output must be ignored, not clobber
        // the live curtain.
        let before = curtain.snapshot(true).monitors_covered;
        let stale = DesiredCurtain {
            active: true,
            mode: PrivacyCurtainMode::Blank,
            image_path: None,
            captured_output: Some("\\\\.\\DISPLAY99".into()),
            emergency_dismissed: false,
        };
        curtain.apply_desired(&stale, dir.path());
        assert_eq!(curtain.snapshot(true).monitors_covered, before);
    }
}
