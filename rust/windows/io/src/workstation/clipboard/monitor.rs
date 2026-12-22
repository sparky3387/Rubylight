//! Own the settings subscriptions and WinRT calls on one pumped STA.
//! The limited worker stays on its original thread, including all identity
//! checks and the independent MTA audio watch. Content requests always get
//! new readings. The same STA can also check the idle feed between requests.

use super::{
    ClipboardPrivacySnapshot, ClipboardRefusal, ClipboardSubscriptions, WinRtGuard, read_snapshot,
};
use anyhow::Result;
use butterpollo_media_policy::workstation::playback::PlaybackInvalidator;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, SetEvent},
    UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
        PeekMessageW, QS_ALLINPUT, WM_QUIT,
    },
};

const TIMEOUT: Duration = Duration::from_secs(2);
const HEARTBEAT_MS: u32 = 250;
// Start the background privacy read well before the verified feed's 100 ms
// readback deadline expires, so a healthy monitor never forces the worker
// control thread to block on a synchronous WinRT read during a live feed.
const REFRESH_AFTER: Duration = Duration::from_millis(20);

type Reply = SyncSender<Result<ClipboardPrivacySnapshot>>;

struct Pump {
    wake: OwnedHandle,
    origin: Instant,
    last_ms: AtomicU64,
    failed: AtomicBool,
    refreshing: AtomicBool,
    verified: Mutex<Option<Instant>>,
}

fn unavailable() -> anyhow::Error {
    ClipboardRefusal::Runtime.into()
}

impl Pump {
    fn new() -> Result<Self> {
        // SAFETY: private auto-reset event, no inheritance or shared name.
        let handle =
            unsafe { CreateEventW(None, false, false, None) }.map_err(|_| unavailable())?;
        Ok(Self {
            // SAFETY: sole owner of the handle returned by CreateEventW.
            wake: unsafe { OwnedHandle::from_raw_handle(handle.0) },
            origin: Instant::now(),
            last_ms: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            refreshing: AtomicBool::new(false),
            verified: Mutex::new(None),
        })
    }

    fn healthy(&self) -> bool {
        let last = self.last_ms.load(Ordering::Acquire);
        if self
            .origin
            .elapsed()
            .saturating_sub(Duration::from_millis(last))
            >= TIMEOUT
        {
            self.failed.store(true, Ordering::Release);
        }
        !self.failed.load(Ordering::Acquire)
    }

    fn signal(&self) -> Result<()> {
        // SAFETY: the shared Pump keeps the event alive on both threads.
        unsafe { SetEvent(HANDLE(self.wake.as_raw_handle())) }.map_err(|_| unavailable())
    }

    fn wait(&self) -> Result<()> {
        let event = HANDLE(self.wake.as_raw_handle());
        // SAFETY: the event stays valid throughout the call. Wake on already
        // queued messages as well as messages arriving during the wait.
        let status = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&[event]),
                HEARTBEAT_MS,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if status != WAIT_TIMEOUT && status != WAIT_OBJECT_0 && status.0 != WAIT_OBJECT_0.0 + 1 {
            return Err(unavailable());
        }
        Ok(())
    }

    fn drain(&self) -> Result<()> {
        // This thread owns no application windows. Dispatch only its own
        // queue, including COM callbacks. Reject a backlog instead of
        // returning a setting while a notification could still be queued.
        for _ in 0..256 {
            let mut message = MSG::default();
            // SAFETY: MSG is writable, no external window or pointer is supplied.
            if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                if !self.healthy() {
                    return Err(unavailable());
                }
                self.last_ms
                    .store(self.origin.elapsed().as_millis() as u64, Ordering::Release);
                return Ok(());
            }
            if message.message == WM_QUIT {
                return Err(unavailable());
            }
            // SAFETY: dispatch the unmodified message just dequeued on this STA.
            unsafe { DispatchMessageW(&message) };
        }
        Err(unavailable())
    }

    fn mark_verified(&self, started: Instant) -> Result<()> {
        *self.verified.lock().map_err(|_| unavailable())? = Some(started);
        Ok(())
    }

    // Only the verified feed asks for these checks. Reading both WinRT
    // settings can take several frame intervals. Start early while busy,
    // without waking the STA periodically for an idle workstation.
    fn recent(&self, now: Instant) -> Result<bool> {
        let last = *self.verified.lock().map_err(|_| unavailable())?;
        if crate::workstation::readback_due(last, now) {
            return Ok(false);
        }
        if last.is_some_and(|at| now.saturating_duration_since(at) >= REFRESH_AFTER)
            && !self.refreshing.swap(true, Ordering::AcqRel)
        {
            self.signal()?;
        }
        Ok(true)
    }

    fn serve(
        &self,
        requests: Receiver<Reply>,
        ready: SyncSender<Result<()>>,
        events: &AtomicU64,
        read: impl Fn() -> Result<ClipboardPrivacySnapshot>,
    ) -> Result<()> {
        self.drain()?;
        ready.send(Ok(())).map_err(|_| unavailable())?;
        loop {
            self.wait()?;
            self.drain()?;
            match requests.try_recv() {
                Ok(reply) => {
                    let result = read();
                    self.drain()?;
                    reply.send(result).map_err(|_| unavailable())?;
                }
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => (),
            }
            if self.refreshing.load(Ordering::Acquire) {
                super::stable_snapshot(events, 0, || {
                    let result = read();
                    self.drain()?;
                    result
                })
                .inspect_err(|_| self.failed.store(true, Ordering::Release))?;
                // The setting values were sampled across the read and only
                // become a verified baseline when that read completed. A
                // prior start timestamp would expire early and force the
                // control thread back into synchronous WinRT reads.
                self.mark_verified(Instant::now())?;
                self.refreshing.store(false, Ordering::Release);
            }
        }
    }
}

pub(super) struct SettingsMonitor {
    pump: Arc<Pump>,
    requests: Option<SyncSender<Reply>>,
    thread: Option<JoinHandle<()>>,
    finished: Receiver<()>,
    invalidate: Option<PlaybackInvalidator>,
}

impl SettingsMonitor {
    pub(super) fn start(events: &Arc<AtomicU64>) -> Result<Self> {
        Self::spawn_inner(Arc::clone(events), read_snapshot, None)
    }

    pub(super) fn start_watched(
        events: &Arc<AtomicU64>,
        invalidate: Option<PlaybackInvalidator>,
    ) -> Result<Self> {
        Self::spawn_inner(Arc::clone(events), read_snapshot, invalidate)
    }

    pub(super) fn spawn(
        events: Arc<AtomicU64>,
        read: impl Fn() -> Result<ClipboardPrivacySnapshot> + Send + 'static,
    ) -> Result<Self> {
        Self::spawn_inner(events, read, None)
    }

    fn spawn_inner(
        events: Arc<AtomicU64>,
        read: impl Fn() -> Result<ClipboardPrivacySnapshot> + Send + 'static,
        invalidate: Option<PlaybackInvalidator>,
    ) -> Result<Self> {
        let pump = Arc::new(Pump::new()?);
        let sta = Arc::clone(&pump);
        let thread_invalidate = invalidate.clone();
        let (send, requests) = mpsc::sync_channel(1);
        let (ready, startup) = mpsc::sync_channel(1);
        let (done, finished) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("workstation-settings".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let owner = thread::current().id();
                    let _runtime = WinRtGuard::new(owner)?;
                    // Locals unwind in reverse order even on partial startup.
                    let _subscriptions = ClipboardSubscriptions::subscribe(
                        owner,
                        &events,
                        thread_invalidate.clone(),
                    )?;
                    sta.serve(requests, ready.clone(), &events, read)
                };
                let result = run();
                sta.failed.store(true, Ordering::Release);
                if result.is_err()
                    && let Some(invalidate) = &thread_invalidate
                {
                    invalidate.invalidate();
                }
                if let Err(error) = result {
                    let _ = ready.try_send(Err(error));
                }
                let _ = done.send(());
            })
            .map_err(|_| unavailable())?;
        let monitor = Self {
            pump,
            requests: Some(send),
            thread: Some(thread),
            finished,
            invalidate,
        };
        startup.recv_timeout(TIMEOUT).map_err(|_| unavailable())??;
        Ok(monitor)
    }

    pub(super) fn healthy(&self) -> bool {
        let healthy = self.pump.healthy()
            && self
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished());
        if !healthy && let Some(invalidate) = &self.invalidate {
            invalidate.invalidate();
        }
        healthy
    }

    pub(super) fn verified(&self, started: Instant) -> Result<()> {
        self.pump.mark_verified(started)
    }

    pub(super) fn recent(&self) -> Result<bool> {
        self.pump.recent(Instant::now())
    }

    pub(super) fn read(&self) -> Result<ClipboardPrivacySnapshot> {
        if !self.healthy() {
            return Err(unavailable());
        }
        // A fresh one-shot response prevents a late read from ever satisfying
        // a different check. Retire on timeout, thread death or transport loss.
        let (reply, result) = mpsc::sync_channel(1);
        let exchange = || {
            self.requests.as_ref()?.try_send(reply).ok()?;
            self.pump.signal().ok()?;
            result.recv_timeout(TIMEOUT).ok().filter(|_| self.healthy())
        };
        exchange().unwrap_or_else(|| {
            self.pump.failed.store(true, Ordering::Release);
            if let Some(invalidate) = &self.invalidate {
                invalidate.invalidate();
            }
            Err(unavailable())
        })
    }
}

impl Drop for SettingsMonitor {
    fn drop(&mut self) {
        drop(self.requests.take());
        let _ = self.pump.signal();
        // A stuck WinRT call must not hang the worker. If it returns later,
        // the closed request channel still causes teardown inside the STA.
        if self.finished.recv_timeout(TIMEOUT).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SettingState, run_acquire, run_recheck};
    use super::*;
    use crate::{os_helpers::ComGuard, workstation::desktop::interactive_console};

    fn disabled() -> ClipboardPrivacySnapshot {
        ClipboardPrivacySnapshot {
            history: SettingState::Disabled,
            roaming: SettingState::Disabled,
        }
    }

    #[test]
    fn pending_readback_never_renews_a_feed_or_extends_its_deadline() {
        let pump = Pump::new().unwrap();
        let start = Instant::now();
        assert!(!pump.recent(start).unwrap());
        pump.mark_verified(start).unwrap();
        assert!(pump.recent(start + Duration::from_millis(19)).unwrap());
        assert!(!pump.refreshing.load(Ordering::Acquire));
        assert!(pump.recent(start + Duration::from_millis(20)).unwrap());
        assert!(pump.refreshing.load(Ordering::Acquire));
        assert!(pump.recent(start + Duration::from_millis(99)).unwrap());
        assert!(!pump.recent(start + Duration::from_millis(100)).unwrap());
        assert!(!pump.recent(start - Duration::from_millis(1)).unwrap());
    }

    #[test]
    fn background_readback_checks_both_samples_and_stops_before_a_late_reply() {
        let pump = Arc::new(Pump::new().unwrap());
        let peer = Arc::clone(&pump);
        let (ready, startup) = mpsc::sync_channel(1);
        let (_send, requests) = mpsc::sync_channel(1);
        let task = thread::spawn(move || {
            let reads = std::cell::Cell::new(0);
            let outcome = peer.serve(requests, ready, &AtomicU64::new(0), || {
                reads.set(reads.get() + 1);
                let mut snapshot = disabled();
                if reads.get() == 2 {
                    snapshot.roaming = SettingState::Enabled;
                }
                Ok(snapshot)
            });
            (outcome, reads.get())
        });
        startup.recv_timeout(TIMEOUT).unwrap().unwrap();
        let at = Instant::now();
        pump.mark_verified(at).unwrap();
        assert!(pump.recent(at + Duration::from_millis(20)).unwrap());
        let (result, reads) = task.join().unwrap();
        assert!(result.is_err());
        assert_eq!(reads, 2);
        assert!(!pump.healthy());
        assert_eq!(*pump.verified.lock().unwrap(), Some(at));
    }

    #[test]
    fn stalled_pump_stays_retired_after_heartbeat_recovers() {
        let mut pump = Pump::new().unwrap();
        pump.origin = Instant::now() - TIMEOUT;
        assert!(!pump.healthy());
        pump.origin = Instant::now();
        assert!(!pump.healthy());
    }

    #[test]
    fn quit_during_read_prevents_a_late_success() {
        let pump = Arc::new(Pump::new().unwrap());
        let peer = Arc::clone(&pump);
        let (ready, startup) = mpsc::sync_channel(1);
        let (send, requests) = mpsc::sync_channel(1);
        let task = thread::spawn(move || {
            peer.serve(requests, ready, &AtomicU64::new(0), || {
                // SAFETY: quit only the private test thread's own message loop.
                unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
                Ok(disabled())
            })
        });
        startup.recv_timeout(TIMEOUT).unwrap().unwrap();
        let (reply, result) = mpsc::sync_channel(1);
        send.send(reply).unwrap();
        pump.signal().unwrap();
        assert!(matches!(
            result.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert!(task.join().unwrap().is_err());
    }

    #[test]
    #[ignore = "limited interactive console only, registration and synthetic replies"]
    fn settings_monitor() {
        let console = interactive_console().unwrap();
        let _audio_apartment = ComGuard::new().unwrap();
        let owner = thread::current().id();
        let events = Arc::new(AtomicU64::new(0));
        let reads = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&reads);
        let monitor = SettingsMonitor::spawn(Arc::clone(&events), move || {
            assert_ne!(thread::current().id(), owner);
            count.fetch_add(1, Ordering::SeqCst);
            Ok(disabled())
        })
        .unwrap();
        // Exercise both halves of a settings check without querying Windows
        // for even a setting. A second MTA initialization must still succeed.
        let _still_mta = ComGuard::new().unwrap();
        let check_console = || {
            anyhow::ensure!(interactive_console().is_ok_and(|current| current == console));
            Ok(())
        };
        let mut state = run_acquire(&events, check_console, || monitor.read()).unwrap();
        let verify = |state: &mut _| {
            run_recheck(
                owner,
                thread::current().id(),
                state,
                &events,
                check_console,
                || monitor.read(),
            )
        };
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(250));
            verify(&mut state).unwrap();
        }
        assert_eq!(reads.load(Ordering::SeqCst), 12);
        // Model a transient settings change with a synthetic notification.
        events.fetch_add(1, Ordering::SeqCst);
        assert!(verify(&mut state).is_err());
        assert!(state.is_invalid());
        assert_eq!(reads.load(Ordering::SeqCst), 12);
        let weak = Arc::downgrade(&monitor.pump);
        drop(monitor);
        assert!(weak.upgrade().is_none());
        check_console().unwrap();
        println!("settings_monitor registered fresh_replies=12 notification_rejected stopped");
    }
}
