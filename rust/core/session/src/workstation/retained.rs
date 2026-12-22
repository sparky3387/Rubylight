//! Own the desktop on a dedicated thread, independently of any stream.
//!
//! The Windows control is apartment-bound. All calls, including destruction,
//! must run on its message-pump thread. The coordinator holds only a channel.
//! Losing that channel releases the control but never authorizes sign-out.

use super::{
    child::{ChildDesktop, ChildSessions},
    provider::ProviderError,
};
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, ProviderError>;

/// Created, used and dropped on the same thread. No Send bound on the owner.
/// A failed open still receives finish on explicit startup rollback. It must
/// distinguish an unstarted control from one that may have created a child.
pub trait DesktopOwner {
    /// Check the deadline again immediately before requesting a new
    /// desktop. Slow preflight must not start a sign-in after cancellation.
    fn open(&mut self, deadline: Instant) -> Result<ChildSessions>;
    fn pump(&mut self) -> Result<()>;
    fn verify(&mut self) -> Result<ChildSessions>;
    /// Recheck sign-out authority locally, including the original logon.
    fn finish(&mut self) -> Result<()>;
}

const PUMP_INTERVAL: Duration = Duration::from_millis(25);
const HEARTBEAT: Duration = Duration::from_millis(500);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(3);
const DROP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

enum Command {
    Verify(SyncSender<Result<ChildSessions>>),
    Finish,
}

struct Running {
    generation: u64,
    commands: Option<SyncSender<Command>>,
    finished: Receiver<Result<()>>,
    ending: bool,
    fenced: bool,
    failed: Option<ProviderError>,
}

/// At most one thread may own a generation. A timeout fences the caller
/// without forgetting the pending cleanup or posting a second sign-out.
pub struct RetainedDesktop {
    factory: Arc<dyn Fn() -> Box<dyn DesktopOwner> + Send + Sync>,
    open_timeout: Duration,
    end_timeout: Duration,
    running: Option<Running>,
    last_generation: u64,
}

impl RetainedDesktop {
    pub fn new(
        factory: impl Fn() -> Box<dyn DesktopOwner> + Send + Sync + 'static,
        open_timeout: Duration,
        end_timeout: Duration,
    ) -> Self {
        Self {
            factory: Arc::new(factory),
            open_timeout,
            end_timeout,
            running: None,
            last_generation: 0,
        }
    }
}

impl Drop for RetainedDesktop {
    fn drop(&mut self) {
        // Release the command channel WITHOUT sending Finish or signing out
        // (Workstation Mode invariant: losing the owner channel never
        // authorizes sign-out), then wait boundedly for the STA thread to
        // finish dropping its control and COM apartment.
        if let Some(mut running) = self.running.take() {
            running.commands.take();
            let _ = running.finished.recv_timeout(DROP_JOIN_TIMEOUT);
        }
    }
}

fn drive(
    mut owner: Box<dyn DesktopOwner>,
    commands: Receiver<Command>,
    opened: SyncSender<Result<ChildSessions>>,
    deadline: Instant,
) -> Result<()> {
    let pair = if Instant::now() >= deadline {
        Err(ProviderError::Unavailable)
    } else {
        owner.open(deadline)
    }
    .and_then(|pair| {
        pair.validate()?;
        Ok(pair)
    });
    let _ = opened.send(pair.clone());
    let verify = |owner: &mut dyn DesktopOwner| {
        let fresh = owner.verify()?;
        if pair.as_ref() != Ok(&fresh) {
            return Err(ProviderError::Unavailable);
        }
        Ok(fresh)
    };
    let mut last = Instant::now();
    loop {
        if pair.is_ok() {
            // A missed heartbeat is never repaired by finding an apparently
            // identical session later. Drop only the local connection.
            owner.pump()?;
            if last.elapsed() >= HEARTBEAT {
                verify(owner.as_mut())?;
                last = Instant::now();
            }
        }
        match commands.recv_timeout(PUMP_INTERVAL) {
            Ok(Command::Verify(reply)) => {
                let fresh = verify(owner.as_mut());
                let _ = reply.send(fresh.clone());
                fresh?;
                last = Instant::now();
            }
            Ok(Command::Finish) => {
                if pair.is_ok() {
                    verify(owner.as_mut())?;
                }
                return owner.finish();
            }
            Err(RecvTimeoutError::Disconnected) => return Err(ProviderError::Unavailable),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

impl ChildDesktop for RetainedDesktop {
    fn connect(&mut self, generation: u64) -> Result<ChildSessions> {
        if self.running.is_some() || generation <= self.last_generation {
            return Err(ProviderError::Unavailable);
        }
        self.last_generation = generation;
        let (commands, requests) = mpsc::sync_channel(2);
        let (ready, opened) = mpsc::sync_channel(1);
        let (done, finished) = mpsc::sync_channel(1);
        let factory = Arc::clone(&self.factory);
        let deadline = Instant::now()
            .checked_add(self.open_timeout)
            .ok_or(ProviderError::Unavailable)?;
        thread::Builder::new()
            .name("workstation-desktop".into())
            .spawn(move || {
                let result = drive(factory(), requests, ready, deadline);
                // drive has already dropped the control and COM apartment.
                let _ = done.send(result);
            })
            .map_err(|_| ProviderError::Unavailable)?;
        let running = self.running.insert(Running {
            generation,
            commands: Some(commands),
            finished,
            ending: false,
            fenced: true,
            failed: None,
        });
        opened
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| ProviderError::failed("desktop opening did not complete"))??;
        running.fenced = false;
        self.recheck(generation)
    }

    fn recheck(&mut self, generation: u64) -> Result<ChildSessions> {
        let running = self
            .running
            .as_mut()
            .filter(|r| r.generation == generation && !r.fenced)
            .ok_or(ProviderError::Unavailable)?;
        let (reply, result) = mpsc::sync_channel(1);
        running.fenced = true;
        running
            .commands
            .as_ref()
            .ok_or(ProviderError::Unavailable)?
            .try_send(Command::Verify(reply))
            .map_err(|_| ProviderError::Unavailable)?;
        let pair = result
            .recv_timeout(VERIFY_TIMEOUT)
            .map_err(|_| ProviderError::Unavailable)??;
        running.fenced = false;
        Ok(pair)
    }

    fn pinned_worker(&self, _: u64) -> Result<Option<super::SessionEvidence>> {
        // This type only hosts the connection on the local STA.
        Ok(None)
    }

    fn end(&mut self, generation: u64) -> Result<()> {
        if generation == 0 || generation != self.last_generation {
            return Err(ProviderError::Unavailable);
        }
        let Some(running) = self.running.as_mut() else {
            return Ok(());
        };
        running.fenced = true;
        if let Some(error) = &running.failed {
            return Err(error.clone());
        }
        if !running.ending {
            // Only a single verification can be outstanding, so the second
            // slot is always reserved for cleanup, including during timeout.
            if let Some(commands) = &running.commands {
                let _ = commands.try_send(Command::Finish);
            }
            running.ending = true;
        }
        match running.finished.recv_timeout(self.end_timeout) {
            Ok(Ok(())) => {
                self.running = None;
                Ok(())
            }
            Err(RecvTimeoutError::Timeout) => Err(ProviderError::failed("desktop cleanup pending")),
            Ok(Err(error)) => {
                running.failed = Some(error.clone());
                Err(error)
            }
            Err(RecvTimeoutError::Disconnected) => {
                running.failed = Some(ProviderError::Unavailable);
                Err(ProviderError::Unavailable)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        rc::Rc,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        },
    };

    const PAIR: ChildSessions = ChildSessions {
        parent: 3,
        child: 7,
    };
    const WAIT: Duration = Duration::from_secs(3);

    #[derive(Default)]
    struct Observations {
        opens: AtomicU32,
        verifies: AtomicU32,
        pumps: AtomicU32,
        ends: AtomicU32,
        fail_open: AtomicBool,
        replacement: AtomicBool,
        fail_pump: AtomicBool,
        stall: Mutex<Option<Receiver<()>>>,
    }

    struct Local {
        // The real STA cannot be sent to a different thread either.
        thread: Rc<thread::ThreadId>,
        seen: Arc<Observations>,
        dropped: mpsc::Sender<()>,
    }

    impl Local {
        fn on_thread(&self) {
            assert_eq!(*self.thread, thread::current().id());
        }
    }

    impl DesktopOwner for Local {
        fn open(&mut self, _: Instant) -> Result<ChildSessions> {
            self.on_thread();
            self.seen.opens.fetch_add(1, SeqCst);
            if self.seen.fail_open.load(SeqCst) {
                return Err(ProviderError::Unavailable);
            }
            Ok(PAIR)
        }
        fn pump(&mut self) -> Result<()> {
            self.on_thread();
            self.seen.pumps.fetch_add(1, SeqCst);
            if self.seen.fail_pump.load(SeqCst) {
                return Err(ProviderError::Unavailable);
            }
            Ok(())
        }
        fn verify(&mut self) -> Result<ChildSessions> {
            self.on_thread();
            self.seen.verifies.fetch_add(1, SeqCst);
            if self.seen.replacement.load(SeqCst) {
                return Ok(ChildSessions { child: 8, ..PAIR });
            }
            Ok(PAIR)
        }
        fn finish(&mut self) -> Result<()> {
            self.on_thread();
            self.seen.ends.fetch_add(1, SeqCst);
            if let Some(wait) = self.seen.stall.lock().unwrap().take() {
                wait.recv_timeout(WAIT).unwrap();
            }
            Ok(())
        }
    }

    impl Drop for Local {
        fn drop(&mut self) {
            self.on_thread();
            let _ = self.dropped.send(());
        }
    }

    fn fixture() -> (RetainedDesktop, Arc<Observations>, Receiver<()>) {
        let caller = thread::current().id();
        let seen = Arc::new(Observations::default());
        let observer = seen.clone();
        let (dropped, finished) = mpsc::channel();
        let desktop = RetainedDesktop::new(
            move || {
                assert_ne!(thread::current().id(), caller);
                Box::new(Local {
                    thread: Rc::new(thread::current().id()),
                    seen: observer.clone(),
                    dropped: dropped.clone(),
                })
            },
            WAIT,
            WAIT,
        );
        (desktop, seen, finished)
    }

    #[test]
    fn one_sta_across_rechecks_and_only_explicit_end_signs_out() {
        let (mut owner, seen, dropped) = fixture();
        assert!(owner.connect(0).is_err());
        assert_eq!(owner.connect(3), Ok(PAIR));
        assert!(owner.connect(4).is_err());
        assert!(owner.recheck(4).is_err());
        assert!(owner.end(2).is_err());
        assert_eq!(owner.recheck(3), Ok(PAIR));
        assert_eq!(seen.opens.load(SeqCst), 1);
        assert!(seen.verifies.load(SeqCst) >= 2 && seen.pumps.load(SeqCst) >= 2);
        assert_eq!(seen.ends.load(SeqCst), 0);
        owner.end(3).unwrap();
        dropped.try_recv().unwrap();
        owner.end(3).unwrap();
        assert!(owner.connect(3).is_err());
        assert_eq!(owner.connect(4), Ok(PAIR));
        assert!(owner.end(3).is_err());
        drop(owner);
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(seen.ends.load(SeqCst), 1);
    }

    #[test]
    fn detached_owner_keeps_pumping_without_consumer_or_cleanup_request() {
        let (mut owner, seen, dropped) = fixture();
        owner.connect(1).unwrap();
        seen.fail_pump.store(true, SeqCst);
        dropped.recv_timeout(WAIT).unwrap();
        assert!(owner.recheck(1).is_err());
        assert!(owner.end(1).is_err());
        assert!(owner.connect(2).is_err());
        assert_eq!(seen.ends.load(SeqCst), 0);
    }

    #[test]
    fn detached_heartbeat_detects_replacement_without_another_request() {
        let (mut owner, seen, dropped) = fixture();
        owner.connect(12).unwrap();
        seen.replacement.store(true, SeqCst);
        dropped.recv_timeout(WAIT).unwrap();
        seen.replacement.store(false, SeqCst);
        assert!(owner.recheck(12).is_err());
        assert!(owner.end(12).is_err());
        assert!(owner.end(12).is_err());
        assert_eq!(seen.ends.load(SeqCst), 0);
    }

    #[test]
    fn expired_attempt_cannot_start_a_late_windows_sign_in() {
        let (mut owner, seen, dropped) = fixture();
        owner.open_timeout = Duration::ZERO;
        assert!(owner.connect(1).is_err());
        assert!(owner.recheck(1).is_err());
        owner.end(1).unwrap();
        dropped.try_recv().unwrap();
        assert_eq!(seen.opens.load(SeqCst), 0);
        assert_eq!(seen.verifies.load(SeqCst), 0);
    }

    #[test]
    fn failed_open_can_only_roll_back_its_own_attempt() {
        let (mut owner, seen, dropped) = fixture();
        seen.fail_open.store(true, SeqCst);
        assert!(owner.connect(1).is_err());
        assert!(owner.recheck(1).is_err());
        assert!(owner.end(2).is_err());
        assert!(owner.connect(2).is_err());
        owner.end(1).unwrap();
        dropped.try_recv().unwrap();
        seen.fail_open.store(false, SeqCst);
        assert_eq!(owner.connect(2), Ok(PAIR));
        owner.end(2).unwrap();
        assert_eq!(seen.ends.load(SeqCst), 2);
    }

    #[test]
    fn drop_releases_channel_and_waits_for_sta_without_signing_out() {
        let (mut owner, seen, dropped) = fixture();
        owner.connect(99).unwrap();
        // Dropping RetainedDesktop must drop the command channel so the STA
        // exits cleanly and drops Local before Drop returns, without calling
        // finish() (sign-out requires explicit end()).
        drop(owner);
        dropped.try_recv().unwrap();
        assert_eq!(seen.ends.load(SeqCst), 0);
    }

    #[test]
    fn delayed_finish_cannot_queue_a_second_signout_or_admit_a_replacement() {
        let (mut owner, seen, _) = fixture();
        let (resume, wait) = mpsc::channel();
        *seen.stall.lock().unwrap() = Some(wait);
        owner.connect(1).unwrap();
        owner.end_timeout = Duration::ZERO;
        assert!(owner.end(1).is_err());
        assert!(owner.end(1).is_err());
        assert!(owner.recheck(1).is_err());
        assert!(owner.connect(2).is_err());
        resume.send(()).unwrap();
        owner.end_timeout = WAIT;
        owner.end(1).unwrap();
        assert_eq!(seen.ends.load(SeqCst), 1);
    }
}
