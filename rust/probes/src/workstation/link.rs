//! Exercise detaching a local consumer without disconnecting the Windows
//! provider. Each attachment uses a fresh single-use pipe. Only fixed-size
//! counters, probe selection bits, identity challenges and a rendezvous ID
//! cross it. There are no pixels, sample buffers or input data on this channel.

use anyhow::{Context, Result, ensure};
use butterpollo_session::workstation::{
    child::ChildSessions,
    presentation::bridge::Port,
    provider::ProviderError,
    supervisor::{confirmation::Server, handshake::Link},
};
use butterpollo_win_io::workstation::identity::WorkerObservation;
use butterpollo_win_io::{ipc::Pipe, process, workstation::identity::WorkerPeer};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

#[path = "link/trial.rs"]
mod trial;
pub(super) use trial::{preflight, requested};

const PREFIX: &str = r"\\.\pipe\Butterpollo.Workstation.Proof.";
const GAP: Duration = Duration::from_secs(3);
// Shorter than a confirmation challenge. Only valid on the reattached,
// process-pinned link between the two independent settings confirmations.
const QUERY: &[u8] = b"quiet?";
const WAIT: &[u8] = b"wait";
const READY: &[u8] = b"quiet";

/// A verified process in the expected Windows session. Pin its creation
/// time as well as the PID to reject process replacement between pipes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Peer {
    pid: u32,
    created: u64,
    session: u32,
}

impl Peer {
    fn check(pid: u32, session: u32) -> Result<Self> {
        let created = process::creation_time(pid);
        ensure!(
            pid != 0 && created != 0 && process::process_session(pid)? == session,
            "peer process is outside the expected session"
        );
        let own = process::image_path(std::process::id()).context("cannot identify local probe")?;
        ensure!(
            process::image_path(pid).is_some_and(|path| path.eq_ignore_ascii_case(&own))
                && process::creation_time(pid) == created,
            "probe image or process changed"
        );
        Ok(Self {
            pid,
            created,
            session,
        })
    }

    fn unchanged(self) -> Result<()> {
        ensure!(
            Self::check(self.pid, self.session)? == self,
            "worker process changed"
        );
        Ok(())
    }
}

fn server() -> Result<(Pipe, String)> {
    let (pipe, name) = Pipe::server(PREFIX)?;
    let id = name
        .strip_prefix(PREFIX)
        .filter(|id| super::valid_link_id(id))
        .context("unexpected rendezvous format")?;
    Ok((pipe, id.to_owned()))
}

fn client(id: &str, peer: Peer) -> Result<Pipe> {
    ensure!(super::valid_link_id(id), "invalid rendezvous");
    peer.unchanged()?;
    let pipe = Pipe::client(&format!("{PREFIX}{id}"), peer.pid, PREFIX)?;
    peer.unchanged()?;
    Ok(pipe)
}

/// Only unit tests may exercise the pipe in a single session. A real linked
/// run must bind the limited child worker before releasing the reconnect ID.
enum Target {
    Child(ChildSessions),
    #[cfg(test)]
    Local(u32),
}

impl Target {
    fn bind(&self, pid: u32) -> Result<(Peer, Option<WorkerPeer>)> {
        match *self {
            Self::Child(sessions) => {
                let peer = Peer::check(pid, sessions.child)?;
                let pinned = WorkerPeer::bind(sessions.parent, sessions.child, pid, peer.created)?;
                Ok((peer, Some(pinned)))
            }
            #[cfg(test)]
            Self::Local(session) => Ok((Peer::check(pid, session)?, None)),
        }
    }
}

/// Console clock just before each successful reply. The two settings
/// confirmations bracket the worker's playback and subsequent pin checks.
/// These timestamps never cross the pipe or participate in authorization.
#[derive(Clone, Copy, Default)]
pub(super) struct SpeakerReplies {
    pub first: Option<Instant>,
    pub permit: Option<Instant>,
    pub second: Option<Instant>,
}

pub(super) struct Consumer {
    first: Option<Pipe>,
    next: Pipe,
    next_id: String,
    worker: Option<Peer>,
    target: Target,
    pin: Option<WorkerPeer>,
    detached: Option<(Instant, u32)>,
    result: Option<Value>,
    confirmations: u64,
    confirmation_limit: u64,
    speakers: bool,
    interrupt: bool,
    pub speaker_replies: SpeakerReplies,
    attention: Option<(u32, Vec<Value>)>,
    proof: Server,
    meters: Option<super::endpoints::Meters>,
}

impl Consumer {
    pub fn for_child(
        sessions: ChildSessions,
        silent_audio: bool,
        speakers: bool,
        meters: Option<super::endpoints::Meters>,
        inspect_focus: bool,
        interrupt: bool,
    ) -> Result<(Self, String)> {
        ensure!(!inspect_focus || !silent_audio, "mixed desktop observation");
        ensure!(meters.is_none() || speakers, "missing speaker pin");
        ensure!(!speakers || silent_audio, "invalid speaker observation");
        ensure!(
            !interrupt || speakers && meters.is_none(),
            "invalid interruption test"
        );
        let (mut link, id) = Self::open(
            Target::Child(sessions),
            super::action_watch::confirmation_limit(silent_audio || inspect_focus),
        )?;
        link.attention = inspect_focus.then(|| (sessions.parent, Vec::new()));
        link.speakers = speakers;
        link.interrupt = interrupt;
        link.meters = meters;
        Ok((link, id))
    }

    fn open(target: Target, confirmation_limit: u64) -> Result<(Self, String)> {
        let (first, id) = server()?;
        let (next, next_id) = server()?;
        Ok((
            Self {
                first: Some(first),
                next,
                next_id,
                worker: None,
                target,
                pin: None,
                detached: None,
                result: None,
                confirmations: 0,
                confirmation_limit,
                speakers: false,
                interrupt: false,
                speaker_replies: SpeakerReplies::default(),
                attention: None,
                proof: Server::default(),
                meters: None,
            },
            id,
        ))
    }

    /// The desktop owner pumps independently. The pin must outlive both
    /// pipes, including the gap when the remote consumer is detached.
    #[cfg(test)]
    pub fn poll(&mut self) -> Result<()> {
        self.poll_verified(&mut || Ok(()))
    }

    pub fn poll_verified(&mut self, verify: &mut impl FnMut() -> Result<()>) -> Result<()> {
        if let Some(meters) = &self.meters {
            meters.check()?;
        }
        if let Some(pin) = &self.pin {
            pin.recheck()?;
        }
        if let Some(first) = self.first.as_ref() {
            if self.worker.is_none() {
                let Some(pid) = first.accept_checked(|pid| {
                    let (worker, pin) = self.target.bind(pid)?;
                    self.worker = Some(worker);
                    self.pin = pin;
                    Ok(true)
                })?
                else {
                    return Ok(());
                };
                ensure!(
                    self.worker.is_some_and(|peer| peer.pid == pid),
                    "unverified worker"
                );
                first.send(&self.next_id)?;
            }
            if let Some(tick) = first.receive::<u32>()? {
                ensure!(tick > 0, "missing initial worker progress");
                self.worker.context("worker missing")?.unchanged()?;
                self.first = None;
                self.detached = Some((Instant::now(), tick));
            }
        } else if self.result.is_none() {
            let worker = self.worker.context("worker missing")?;
            if !self.next.connected(worker.pid)? {
                return Ok(());
            }
            worker.unchanged()?;
            if let Some(tick) = self.next.receive::<u32>()? {
                let (since, before) = self.detached.context("missing detach")?;
                let elapsed = since.elapsed();
                ensure!(
                    elapsed >= GAP && tick.saturating_sub(before) >= 8,
                    "insufficient work across the consumer disconnect"
                );
                if let Some(pin) = &self.pin {
                    pin.recheck()?;
                }
                self.next.send(&(
                    tick,
                    self.speakers,
                    self.meters.is_some(),
                    self.attention.is_some(),
                    self.interrupt,
                ))?;
                self.result = Some(json!({
                    "worker_pid":worker.pid, "process_unchanged":true,
                    "active_ticks":tick - before, "detached_ms":elapsed.as_millis(),
                    "reattached":true, "isolation_verified":false,
                }));
            }
        } else if let Some(challenge) = self.next.receive_bytes()? {
            let peer = self.worker.context("worker missing")?;
            ensure!(
                self.confirmations < self.confirmation_limit && self.next.connected(peer.pid)?,
                "invalid observation request"
            );
            peer.unchanged()?;
            // No replies to a same-session test peer, or after any drift in
            // the console logon, WTS pair, worker process or limited token.
            let pin = self.pin.as_ref().context("missing worker pin")?;
            if let Some(mode) = requested()?
                && challenge == mode.name().as_bytes()
            {
                let result = self.result.as_mut().context("missing resumed link")?;
                ensure!(
                    self.confirmations == super::SETTINGS_CONFIRMATIONS + 1
                        && result.get("paired_trial").is_none(),
                    "unexpected paired trial"
                );
                result["paired_trial"] = trial::console(&self.next, peer, mode, || {
                    verify()?;
                    peer.unchanged()?;
                    pin.recheck()
                })?;
                return Ok(());
            }
            if challenge == QUERY {
                ensure!(self.confirmations == 1, "unexpected quiet check");
                let meters = self.meters.as_ref().context("missing output meters")?;
                let ready = meters.permit()?;
                pin.recheck()?;
                if ready {
                    self.speaker_replies.permit = Some(Instant::now());
                }
                self.next.send_bytes(if ready { READY } else { WAIT })?;
                return Ok(());
            }
            // The console reads only its own desktop. Both observations are
            // inside the worker's request/reply interval, around revalidation.
            let before = self
                .attention
                .as_ref()
                .map(|(session, _)| super::attention::Sample::capture(*session));
            let reply = self
                .proof
                .answer(&challenge, || {
                    pin.confirmation().map_err(|_| ProviderError::Unavailable)
                })
                .map_err(|_| anyhow::anyhow!("worker confirmation failed"))?;
            if let (Some((session, samples)), Some(before)) = (&mut self.attention, before) {
                samples.push(before.finish(super::attention::Sample::capture(*session)));
                pin.recheck()?;
            }
            if self.confirmations == 0
                && let Some(meters) = &self.meters
            {
                meters.arm()?;
                pin.recheck()?;
            }
            if self.speakers {
                match self.confirmations {
                    0 => self.speaker_replies.first = Some(Instant::now()),
                    1 => self.speaker_replies.second = Some(Instant::now()),
                    _ => {}
                }
            }
            self.next.send_bytes(&reply)?;
            self.confirmations += 1;
        }
        Ok(())
    }

    fn verify_child(&self, pair: ChildSessions) -> Result<()> {
        let session = self
            .pin
            .as_ref()
            .context("missing child worker process")?
            .session_evidence()?;
        ensure!(
            session.console_session_id == pair.parent
                && session.target.session_id == pair.child
                && session.verify().is_ok(),
            "worker session identity was lost"
        );
        Ok(())
    }

    pub fn finish(&mut self) -> Result<Value> {
        self.worker.context("no worker connected")?.unchanged()?;
        let mut result = self.result.take().context("worker did not resume")?;
        match self.target {
            Target::Child(pair) => {
                self.verify_child(pair)?;
                if let Some(meters) = self.meters.take() {
                    result["output_meters"] = meters.finish()?;
                }
                result["settings_confirmations"] =
                    json!(self.confirmations.min(super::SETTINGS_CONFIRMATIONS));
                result["action_confirmations"] = json!(
                    self.confirmations
                        .saturating_sub(super::SETTINGS_CONFIRMATIONS)
                );
                if let Some((_, samples)) = self.attention.take() {
                    result["passive_focus"] = Value::Array(samples);
                }
                if requested()?.is_some() && result.get("paired_trial").is_none() {
                    result["paired_trial"] = json!({"status":"not_ready"});
                }
                result["worker_process_pinned"] = json!(true);
            }
            #[cfg(test)]
            Target::Local(_) => result["worker_process_pinned"] = json!(false),
        }
        Ok(result)
    }
}

pub(super) struct Producer {
    parent: Peer,
    pipe: Option<Arc<Pipe>>,
    proof: RefCell<Option<Link<ProofPort>>>,
    next: Option<(Instant, String)>,
    sent: Option<u32>,
    confirmed: bool,
    inspect_focus: bool,
    tone: bool,
    speakers: bool,
    interrupt: bool,
}

// The diagnostic never gets a production WorkerIdentity. It uses the same
// bounded challenge codec over the two verified probe processes' local link.
struct ProofPort(Arc<Pipe>);
impl Port for ProofPort {
    fn try_send(&mut self, data: &[u8]) -> Result<bool, ProviderError> {
        self.0
            .send_bytes(data)
            .map_err(|_| ProviderError::Unavailable)?;
        Ok(true)
    }
    fn try_receive(&mut self) -> Result<Option<Vec<u8>>, ProviderError> {
        self.0
            .receive_bytes()
            .map_err(|_| ProviderError::Unavailable)
    }
}

/// Only held between the two settings confirmations, while the parent
/// reads the meters. The main thread sends no challenges in this interval.
pub(super) struct ToneGuard {
    parent: Peer,
    pipe: Arc<Pipe>,
    pending: Cell<Option<Instant>>,
}

impl ToneGuard {
    pub fn check(&self) -> Result<()> {
        self.parent.unchanged()?;
        if self.pending.get().is_none() {
            ensure!(
                self.pipe.receive_bytes()?.is_none(),
                "unexpected meter response"
            );
        }
        Ok(())
    }

    /// On a quiet timeout a single requested reply may still be in flight.
    /// Consume that reply before the second settings confirmation. A late
    /// grant is discarded and can never start or retry playback.
    pub fn finish(&self) -> Result<()> {
        while self.pending.get().is_some() {
            let _ = self.permit()?;
            if self.pending.get().is_some() {
                std::thread::sleep(Duration::from_millis(3));
            }
        }
        self.check()
    }

    /// Keep feeding silent buffers while the console samples all outputs.
    /// There is never more than one outstanding query on the private pipe.
    pub fn permit(&self) -> Result<bool> {
        let Some(sent) = self.pending.get() else {
            self.check()?;
            self.pipe.send_bytes(QUERY)?;
            self.pending.set(Some(Instant::now()));
            return Ok(false);
        };
        ensure!(
            sent.elapsed() < Duration::from_millis(450),
            "meter reply expired"
        );
        let Some(reply) = self.pipe.receive_bytes()? else {
            return Ok(false);
        };
        self.pending.set(None);
        match reply.as_slice() {
            READY => Ok(true),
            WAIT => Ok(false),
            _ => anyhow::bail!("unexpected meter response"),
        }
    }
}

impl Producer {
    pub fn paired_trial(&self, parent: u32, child: u32) -> Result<Value> {
        let mode = requested()?.context("worker trial opt-in missing")?;
        self.check_live()?;
        let worker = WorkerObservation::capture(parent, child)?;
        let pipe = self.pipe.as_ref().context("missing trial control")?;
        trial::child(pipe, self.parent, mode, || {
            self.parent.unchanged()?;
            worker.recheck()
        })
    }

    pub fn tone_guard(&self) -> Result<ToneGuard> {
        ensure!(self.tone() && self.speakers(), "no tone request");
        self.check_live()?;
        Ok(ToneGuard {
            parent: self.parent,
            pipe: self.pipe.clone().context("missing meter link")?,
            pending: Cell::new(None),
        })
    }

    pub fn inspect_focus(&self) -> bool {
        self.confirmed && self.inspect_focus
    }

    pub fn tone(&self) -> bool {
        self.confirmed && self.tone
    }

    pub fn speakers(&self) -> bool {
        self.confirmed && self.speakers
    }

    pub fn interrupt(&self) -> bool {
        self.confirmed && self.interrupt
    }

    /// A limited worker can have no Windows API view of the parent-child
    /// association. Require a new, bounded round trip to the verified console
    /// process for each probe check. This never grants a production identity.
    pub fn verify_child(&self, parent: u32, child: u32) -> Result<()> {
        self.check_live()?;
        ensure!(
            parent != child
                && self.parent.session == parent
                && process::current_session()? == child
                && process::console_session() == parent,
            "wrong observation session"
        );
        let local = WorkerObservation::capture(parent, child)?;
        self.verify_observation(&local)
    }

    pub fn verify_observation(&self, worker: &WorkerObservation) -> Result<()> {
        self.check_live()?;
        let identity = worker.confirmation()?;
        self.proof
            .try_borrow_mut()
            .context("concurrent confirmation")?
            .as_mut()
            .context("missing confirmation link")?
            .confirm(identity)
            .map_err(|_| anyhow::anyhow!("worker confirmation failed"))?;
        self.check_live()?;
        worker.recheck()
    }

    /// Outside a request, require a live peer and no unsolicited messages.
    pub fn check_live(&self) -> Result<()> {
        ensure!(self.confirmed, "consumer has not reattached");
        self.parent.unchanged()?;
        let pipe = self.pipe.as_ref().context("consumer is detached")?;
        ensure!(pipe.receive_bytes()?.is_none(), "unexpected consumer data");
        Ok(())
    }

    pub fn new(id: &str, pid: u32, session: u32) -> Result<Self> {
        let parent = Peer::check(pid, session)?;
        Ok(Self {
            parent,
            pipe: Some(Arc::new(client(id, parent)?)),
            proof: RefCell::new(None),
            next: None,
            sent: None,
            confirmed: false,
            inspect_focus: false,
            tone: false,
            speakers: false,
            interrupt: false,
        })
    }

    /// Advance only on positively observed active worker ticks. The consumer
    /// keeps Windows connected even when both ends of the first pipe close.
    pub fn tick(&mut self, ticks: u32) -> Result<bool> {
        if self.confirmed {
            return Ok(false);
        }
        if let Some((since, id)) = &self.next {
            if since.elapsed() >= GAP + Duration::from_millis(750) {
                let pipe = client(id, self.parent)?;
                pipe.send(&ticks)?;
                self.pipe = Some(Arc::new(pipe));
                self.sent = Some(ticks);
                self.next = None;
            }
        } else if let Some(pipe) = &self.pipe {
            if let Some(expected) = self.sent {
                if let Some((ack, speakers, tone, focus, interrupt)) =
                    pipe.receive::<(u32, bool, bool, bool, bool)>()?
                {
                    ensure!(!interrupt || speakers && !tone, "invalid interruption test");
                    self.interrupt = interrupt;
                    ensure!(!focus || !speakers, "mixed desktop observation");
                    self.inspect_focus = focus;
                    ensure!(!tone || speakers, "missing speaker route");
                    self.tone = tone;
                    ensure!(expected == ack, "stale consumer reply");
                    self.parent.unchanged()?;
                    *self.proof.get_mut() = Some(Link::new(ProofPort(pipe.clone())));
                    self.speakers = speakers;
                    self.confirmed = true;
                    return Ok(true);
                }
            } else if let Some(id) = pipe.receive::<String>()? {
                ensure!(super::valid_link_id(&id), "invalid resume rendezvous");
                pipe.send(&ticks)?;
                self.pipe = None;
                self.next = Some((Instant::now(), id));
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_pipe_confirms_the_same_logons_and_refuses_a_replacement() -> Result<()> {
        use super::super::{PATTERN_CONFIRMATIONS, SETTINGS_CONFIRMATIONS};
        use butterpollo_session::workstation::supervisor::{WorkerStamp, confirmation::Identity};
        const REPLACE_AT: u64 = SETTINGS_CONFIRMATIONS + PATTERN_CONFIRMATIONS;
        let identity = |created| {
            Identity::new(
                ChildSessions {
                    parent: 1,
                    child: 2,
                },
                WorkerStamp {
                    pid: 33,
                    created,
                    logon: 11,
                },
                123,
                245,
            )
            .unwrap()
        };
        let (pipe, id) = server()?;
        let peer = Peer::check(std::process::id(), process::current_session()?)?;
        let mut link = Link::new(ProofPort(Arc::new(client(&id, peer)?)));
        ensure!(pipe.connected(peer.pid)?, "test pipe unavailable");
        let (done, wait) = std::sync::mpsc::channel();
        let responder = std::thread::spawn(move || -> Result<()> {
            let mut proof = Server::default();
            let start = Instant::now();
            let mut count = 0;
            while start.elapsed() < Duration::from_secs(5) {
                if let Some(request) = pipe.receive_bytes()? {
                    let result = proof.answer(&request, || {
                        Ok(identity(if count == REPLACE_AT { 321 } else { 320 }))
                    });
                    if count == REPLACE_AT {
                        ensure!(result.is_err(), "changed process accepted");
                        return Ok(());
                    }
                    pipe.send_bytes(&result.map_err(|_| anyhow::anyhow!("unexpected refusal"))?)?;
                    count += 1;
                }
                if wait.try_recv().is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            anyhow::bail!("missing confirmation request")
        });
        let result = (|| -> Result<()> {
            for _ in 0..SETTINGS_CONFIRMATIONS {
                ensure!(
                    link.confirm(identity(320)).is_ok(),
                    "valid confirmation rejected"
                );
            }
            // As in the child, give the existing link to the capture thread.
            // A second link would reset the sequence and lose the worker pin.
            let mut link = std::thread::spawn(move || -> Result<_> {
                for _ in 0..PATTERN_CONFIRMATIONS {
                    ensure!(
                        link.confirm(identity(320)).is_ok(),
                        "picture confirmation failed"
                    );
                }
                Ok(link)
            })
            .join()
            .unwrap()?;
            ensure!(link.confirm(identity(320)).is_err(), "replacement accepted");
            ensure!(link.confirm(identity(320)).is_err(), "retired link resumed");
            Ok(())
        })();
        let _ = done.send(());
        responder.join().unwrap()?;
        result
    }

    #[test]
    fn quiet_timeout_drains_only_the_outstanding_reply() -> Result<()> {
        let session = process::current_session()?;
        let pid = std::process::id();
        for answer in [WAIT, READY] {
            let (pipe, id) = server()?;
            let parent = Peer::check(pid, session)?;
            let guard = ToneGuard {
                parent,
                pipe: Arc::new(client(&id, parent)?),
                pending: Cell::new(None),
            };
            ensure!(pipe.connected(pid)?);
            assert!(!guard.permit()?);
            assert_eq!(pipe.receive_bytes()?.unwrap(), QUERY);
            pipe.send_bytes(answer)?;
            guard.finish()?;
            assert!(guard.pending.get().is_none());
            assert!(pipe.receive_bytes()?.is_none());
            pipe.send_bytes(answer)?;
            assert!(guard.finish().is_err());
        }
        Ok(())
    }

    #[test]
    fn private_consumer_requires_the_same_process_after_a_real_detach() -> Result<()> {
        let session = process::current_session()?;
        let pid = std::process::id();
        let (mut consumer, id) = Consumer::open(Target::Local(session), 0)?;
        assert!(Producer::new(&id, pid, session.wrapping_add(1)).is_err());
        let mut producer = Producer::new(&id, pid, session)?;
        assert!(producer.check_live().is_err());
        consumer.poll()?;
        assert!(!producer.tick(1)?);
        consumer.poll()?;
        assert!(consumer.first.is_none() && producer.pipe.is_none());
        assert!(consumer.result.is_none());
        let mut replaced = consumer.worker.unwrap();
        replaced.created ^= 1;
        assert!(replaced.unchanged().is_err());
        assert!(!producer.tick(3)?);
        assert!(producer.pipe.is_none());
        let gap = Duration::from_secs(4);
        producer.next.as_mut().unwrap().0 -= gap;
        consumer.detached.as_mut().unwrap().0 -= gap;
        assert!(!producer.tick(17)?);
        consumer.poll()?;
        assert!(producer.tick(18)?);
        producer.check_live()?;
        assert!(!producer.tick(19)?);
        assert!(producer.verify_child(session, session).is_err());
        producer.pipe.as_ref().unwrap().send_bytes(&[1; 24])?;
        assert!(consumer.poll().is_err());
        producer.check_live()?;
        assert_eq!(consumer.confirmations, 0);
        let result = consumer.finish()?;
        assert_eq!(result["active_ticks"], 16);
        assert_eq!(result["reattached"], true);
        assert_eq!(result["isolation_verified"], false);
        assert_eq!(result["worker_process_pinned"], false);
        consumer.next.send(&17u32)?;
        assert!(producer.check_live().is_err());
        drop(consumer);
        assert!(producer.check_live().is_err());
        Ok(())
    }

    // Exercise the real transport and wall clock with a second instance
    // of the test executable. No Windows child session or RDP required.
    #[test]
    fn private_consumer_reopens_across_processes() -> Result<()> {
        const NAME: &str = "RUBYLIGHT_TEST_CONSUMER_LINK";
        let session = process::current_session()?;
        if let Ok(value) = std::env::var(NAME) {
            let (pid, id) = value.split_once('/').context("missing test rendezvous")?;
            let mut producer = Producer::new(id, pid.parse()?, session)?;
            for tick in 1..=100 {
                if producer.tick(tick)? {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            anyhow::bail!("consumer did not acknowledge second attachment");
        }

        let (mut consumer, id) = Consumer::open(Target::Local(session), 0)?;
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "link::tests::private_consumer_reopens_across_processes",
            ])
            .env(NAME, format!("{}/{}", std::process::id(), id))
            .spawn()?;
        let started = Instant::now();
        let check = (|| -> Result<()> {
            while consumer.result.is_none() {
                ensure!(
                    child.try_wait()?.is_none() && started.elapsed() < Duration::from_secs(10),
                    "test worker exited or stalled"
                );
                consumer.poll()?;
                if consumer.result.is_none() {
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
            let proof = consumer.finish()?;
            assert_eq!(proof["worker_pid"], child.id());
            assert!(proof["detached_ms"].as_u64().unwrap() >= 3000);
            Ok(())
        })();
        if check.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        check?;
        ensure!(status.success(), "producer failed");
        Ok(())
    }

    #[test]
    fn reconnect_without_elapsed_time_or_progress_cannot_pass() -> Result<()> {
        for (elapsed, ticks) in [(0, 20), (4, 2)] {
            let session = process::current_session()?;
            let (mut consumer, id) = Consumer::open(Target::Local(session), 0)?;
            let mut producer = Producer::new(&id, std::process::id(), session)?;
            consumer.poll()?;
            producer.tick(1)?;
            consumer.poll()?;
            producer.next.as_mut().unwrap().0 -= Duration::from_secs(4);
            consumer.detached.as_mut().unwrap().0 -= Duration::from_secs(elapsed);
            producer.tick(ticks)?;
            assert!(consumer.poll().is_err());
            assert!(consumer.finish().is_err());
        }
        Ok(())
    }
}
