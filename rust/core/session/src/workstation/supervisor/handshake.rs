//! Fresh console corroboration for the private child worker. A local desktop
//! observation can temporarily be incomplete at sign-in. None of the worker's
//! device, app or media paths may start during this wait.

use super::{
    ProviderError, Result,
    bridge::Port,
    confirmation::{Client, Identity},
    require,
};
use std::time::{Duration, Instant};

const RESPONSE: Duration = Duration::from_secs(1);
const DESKTOP: Duration = Duration::from_secs(15);

/// Only a positive console check paired with a complete worker observation
/// may return a value. A missing input desktop is the sole retryable state.
/// Errors, a lost channel, or expiry retire this link permanently.
pub struct Link<P> {
    active: Option<(Client, P)>,
}

impl<P: Port> Link<P> {
    pub fn new(pipe: P) -> Self {
        Self {
            active: Some((Client::default(), pipe)),
        }
    }

    /// Check one complete observation, with no startup grace period.
    pub fn confirm(&mut self, local: Identity) -> Result<()> {
        self.check(local, &mut Clock::start())
    }

    /// Between challenges the supervisor can only close the channel. A
    /// queued response here is unsolicited. This check grants no identity.
    pub fn check_open(&mut self) -> Result<()> {
        let (client, mut pipe) = self.active.take().ok_or(ProviderError::Unavailable)?;
        require(pipe.try_receive()?.is_none())?;
        self.active = Some((client, pipe));
        Ok(())
    }

    pub fn enter<T>(&mut self, sample: impl FnMut() -> Result<(Identity, Option<T>)>) -> Result<T> {
        self.startup(sample, &mut Clock::start())
    }

    fn startup<T>(
        &mut self,
        mut sample: impl FnMut() -> Result<(Identity, Option<T>)>,
        clock: &mut impl Time,
    ) -> Result<T> {
        let start = clock.now();
        let result = (|| {
            while self.active.is_some() && clock.now().saturating_sub(start) < DESKTOP {
                let (local, ready) = sample()?;
                self.check(local, clock)?;
                require(clock.now().saturating_sub(start) < DESKTOP)?;
                if let Some(value) = ready {
                    return Ok(value);
                }
                clock.sleep(Duration::from_millis(100));
            }
            Err(ProviderError::Unavailable)
        })();
        if result.is_err() {
            self.active = None;
        }
        result
    }

    fn check(&mut self, local: Identity, clock: &mut impl Time) -> Result<()> {
        let (mut client, mut pipe) = self.active.take().ok_or(ProviderError::Unavailable)?;
        let start = clock.now();
        client.confirm(local, |challenge| {
            require(pipe.try_receive()?.is_none() && pipe.try_send(challenge)?)?;
            loop {
                require(clock.now().saturating_sub(start) < RESPONSE)?;
                if let Some(reply) = pipe.try_receive()? {
                    require(pipe.try_receive()?.is_none())?;
                    return Ok(reply);
                }
                clock.poll(&pipe);
            }
        })?;
        require(clock.now().saturating_sub(start) < RESPONSE)?;
        self.active = Some((client, pipe));
        Ok(())
    }
}

trait Time {
    fn now(&self) -> Duration;
    fn sleep(&mut self, interval: Duration);
    fn poll(&mut self, port: &impl Port) {
        port.wait_for_retry(Duration::from_micros(250));
    }
}

struct Clock(Instant);

impl Clock {
    fn start() -> Self {
        Self(Instant::now())
    }
}

impl Time for Clock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&mut self, interval: Duration) {
        std::thread::sleep(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        child::ChildSessions,
        supervisor::{WorkerStamp, confirmation::Server},
    };
    use std::{cell::Cell, collections::VecDeque, rc::Rc};

    #[derive(Default)]
    struct FakeTime(Duration);
    impl Time for FakeTime {
        fn now(&self) -> Duration {
            self.0
        }
        fn poll(&mut self, _: &impl Port) {
            self.sleep(Duration::from_micros(250));
        }
        fn sleep(&mut self, interval: Duration) {
            self.0 += interval;
        }
    }

    fn identity(created: u64) -> Identity {
        Identity::new(
            ChildSessions {
                parent: 1,
                child: 2,
            },
            WorkerStamp {
                pid: 3,
                created,
                logon: 4,
            },
            100,
            200,
        )
        .unwrap()
    }

    #[derive(Default)]
    struct Loopback {
        server: Server,
        observations: Rc<Cell<u32>>,
        queue: VecDeque<Vec<u8>>,
        skip: bool,
        duplicate: bool,
        refuse: bool,
        changed: bool,
    }

    impl Port for Loopback {
        fn try_send(&mut self, data: &[u8]) -> Result<bool> {
            if self.refuse {
                return Ok(false);
            }
            let reply = self.server.answer(data, || {
                self.observations.set(self.observations.get() + 1);
                Ok(identity(if self.changed { 302 } else { 300 }))
            })?;
            if !self.skip {
                self.queue.push_back(reply.to_vec());
            }
            if self.duplicate {
                self.queue.push_back(reply.to_vec());
            }
            Ok(true)
        }
        fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.queue.pop_front())
        }
    }

    #[test]
    fn unexpected_traffic_between_confirmations_retires_the_link() {
        let mut link = Link::new(Loopback::default());
        link.confirm(identity(300)).unwrap();
        link.check_open().unwrap();
        link.active.as_mut().unwrap().1.queue.push_back(vec![1]);
        assert!(link.check_open().is_err());
        assert!(link.check_open().is_err());
        assert!(link.confirm(identity(300)).is_err());
    }

    #[test]
    fn late_input_desktop_requires_fresh_console_evidence_throughout() {
        let mut clock = FakeTime::default();
        let pipe = Loopback::default();
        let observations = pipe.observations.clone();
        let mut link = Link::new(pipe);
        let mut n = 0;
        let desktop = link
            .startup(
                || {
                    n += 1;
                    Ok((identity(300), (n == 105).then_some("ready")))
                },
                &mut clock,
            )
            .unwrap();
        assert_eq!(desktop, "ready");
        assert_eq!(clock.now(), Duration::from_millis(10400));
        assert_eq!(observations.get(), 105);
        link.confirm(identity(300)).unwrap();
        assert_eq!(observations.get(), 106);
        link.active.as_mut().unwrap().1.changed = true;
        assert!(link.confirm(identity(300)).is_err());
        assert!(link.confirm(identity(300)).is_err());
        assert_eq!(observations.get(), 107);
    }

    #[test]
    fn absent_desktop_expires_and_changed_worker_cannot_finish_startup() {
        for cause in ["timeout", "local_change", "unknown"] {
            let mut clock = FakeTime::default();
            let mut n = 0;
            let mut link = Link::new(Loopback::default());
            assert!(
                link.startup(
                    || {
                        n += 1;
                        if n == 3 && cause != "timeout" {
                            require(cause != "unknown")?;
                            return Ok((identity(301), Some(())));
                        }
                        Ok((identity(300), None))
                    },
                    &mut clock
                )
                .is_err()
            );
            if cause == "timeout" {
                assert_eq!(clock.now(), DESKTOP);
            } else {
                assert_eq!(n, 3);
            }
            assert!(link.confirm(identity(300)).is_err());
        }
    }

    #[test]
    fn never_adopt_an_unsolicited_late_duplicate_or_refused_confirmation() {
        for cause in ["unsolicited", "duplicate", "refused", "late", "different"] {
            let mut pipe = Loopback {
                skip: cause == "late",
                duplicate: cause == "duplicate",
                refuse: cause == "refused",
                changed: cause == "different",
                ..Loopback::default()
            };
            if cause == "unsolicited" {
                pipe.queue.push_back(vec![0; 40]);
            }
            let mut link = Link::new(pipe);
            let mut clock = FakeTime::default();
            assert!(link.check(identity(300), &mut clock).is_err());
            assert_eq!(clock.now() >= RESPONSE, cause == "late");
            assert!(link.confirm(identity(300)).is_err());
        }
    }
}
