//! Per-window capture scheduling. A deadline only permits an attempt. The
//! worker and live publisher must still pass every capture and delivery check.

use super::{
    Coordinator, CoordinatorError, CoordinatorLock, Feed, ProviderError, Surface, WindowSource,
    WorkstationProvider, stale, unavailable,
};
use butterpollo_media_policy::workstation::{
    Activity, CaptureAction, Decision, MAX_BITRATE_KBPS, MAX_FPS, MAX_SAMPLE_GAP, NegotiatedCaps,
    Profile, Sample, UserChoices, WorkstationGovernor, cadence::Cadence,
};
use std::time::{Duration, Instant};

/// Immutable projection from the already negotiated encoder. No client
/// command may raise either limit or change the negotiated pixel format.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    rate_millihz: u32,
    bitrate_kbps: u32,
    full_chroma: bool,
    pub(super) window: Option<super::video::WindowFormat>,
}

impl StreamFormat {
    pub fn new(
        rate_millihz: u32,
        bitrate_kbps: u32,
        full_chroma: bool,
    ) -> Result<Self, ProviderError> {
        if !(1000..=MAX_FPS * 1000).contains(&rate_millihz)
            || !(1..=MAX_BITRATE_KBPS).contains(&bitrate_kbps)
        {
            return Err(ProviderError::Unavailable);
        }
        Ok(Self {
            rate_millihz,
            bitrate_kbps,
            full_chroma,
            window: None,
        })
    }

    pub fn rate_millihz(self) -> u32 {
        self.rate_millihz
    }
    pub fn bitrate_kbps(self) -> u32 {
        self.bitrate_kbps
    }
    pub fn full_chroma(self) -> bool {
        self.full_chroma
    }

    fn caps(self) -> NegotiatedCaps {
        NegotiatedCaps {
            min_fps: 1,
            max_fps: self.rate_millihz.div_ceil(1000),
            min_bitrate_kbps: 1,
            max_bitrate_kbps: self.bitrate_kbps,
            full_chroma: self.full_chroma,
        }
    }

    fn interval(self) -> Duration {
        Duration::from_nanos(1_000_000_000_000u64.div_ceil(u64::from(self.rate_millihz)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickState {
    /// No worker traffic was needed yet.
    Waiting,
    /// The worker had no fresh image. Never recycle a previous picture.
    Idle,
    /// Only poll the pending submission until it finishes.
    Encoding,
    /// Deliver this picture to each authorized receiver before advancing.
    Picture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    pub state: TickState,
    pub next_due: Instant,
    pub decision: Decision,
    /// Elapsed submission through completion including worker IPC. This is
    /// per-window service time, not the physical game's frame time or GPU use.
    pub service_time: Option<Duration>,
}

pub(super) struct Pacing {
    pub(super) format: StreamFormat,
    governor: WorkstationGovernor,
    cadence: Cadence,
    origin: Instant,
    last_tick: Instant,
    last_attempt: Option<Duration>,
    activity: Activity,
    discontinuous: bool,
    service: Option<Duration>,
    poll_due: Option<Instant>,
    decision: Decision,
}

impl Pacing {
    fn new(format: StreamFormat, origin: Instant) -> Self {
        let governor =
            WorkstationGovernor::new(format.caps(), Profile::default(), UserChoices::default());
        let decision = governor.current_decision();
        Self {
            format,
            governor,
            decision,
            origin,
            last_tick: origin,
            last_attempt: None,
            cadence: Cadence::default(),
            activity: Activity::NONE,
            discontinuous: false,
            service: None,
            poll_due: None,
        }
    }

    pub(super) fn completed(&mut self, time: Duration) {
        self.service = Some(time);
    }

    pub(super) fn input(&mut self) {
        self.activity.input = true;
    }

    pub(super) fn refresh(&mut self) {
        self.activity.content_changed = true;
    }

    fn record(&mut self, now: Instant, sample: Sample) -> Result<(), CoordinatorError> {
        if now < self.last_tick {
            return Err(unavailable());
        }
        // Keep short-lived wakeups across polls and early timer callbacks.
        self.activity.input |= sample.activity.input;
        self.activity.content_changed |= sample.activity.content_changed;
        self.activity.video |= sample.activity.video;
        self.discontinuous |= sample.discontinuous || now - self.last_tick > MAX_SAMPLE_GAP;
        if self.discontinuous {
            self.service = None;
        }
        self.last_tick = now;
        Ok(())
    }

    fn due(&self, pending: bool) -> Result<Instant, CoordinatorError> {
        if pending {
            return self.poll_due.ok_or_else(unavailable);
        }
        let now = self.last_tick - self.origin;
        let mut deadline = self
            .cadence
            .next_due(
                now,
                self.decision,
                self.activity.any() || self.discontinuous,
            )
            .map_err(|_| unavailable())?;
        // The governor works in whole FPS. Preserve a negotiated fractional
        // ceiling such as 59.94 even when the nominal target is 60.
        if !self.format.rate_millihz.is_multiple_of(1000)
            && let Some(last) = self.last_attempt
        {
            deadline = deadline.max(last.saturating_add(self.format.interval()));
        }
        self.origin.checked_add(deadline).ok_or_else(unavailable)
    }

    fn begin(&mut self, mut sample: Sample) -> Result<bool, CoordinatorError> {
        if self.last_tick < self.due(false)? {
            return Ok(false);
        }
        let elapsed = self.last_tick - self.origin;
        if !self
            .cadence
            .started(
                elapsed,
                self.decision,
                self.activity.any() || self.discontinuous,
            )
            .map_err(|_| unavailable())?
        {
            return Ok(false);
        }
        sample.activity = std::mem::take(&mut self.activity);
        sample.discontinuous = std::mem::take(&mut self.discontinuous);
        // Consume a completed measurement at most once. A missing sample
        // cannot count as sustained encoder or network pressure.
        if let Some(duration) = self.service.take()
            && sample.frame_time_us.is_none()
            && sample.frame_budget_us.is_none()
        {
            sample.frame_time_us = Some(u32::try_from(duration.as_micros()).unwrap_or(u32::MAX));
            sample.frame_budget_us = Some(1_000_000u32.div_ceil(self.decision.target_fps));
        }
        self.decision = self
            .governor
            .observe(elapsed, sample)
            .map_err(|_| unavailable())?;
        // The deadline was computed from the preceding decision. A new
        // throttle or idle decision governs the *next* interval. Do not
        // discard the wakeup or sample by waiting a second interval here.
        self.last_attempt = Some(elapsed);
        Ok(true)
    }
}

impl<S: WindowSource> Feed<S> {
    pub fn paced(surface: Surface, source: S, format: StreamFormat) -> Self {
        let mut feed = Self::new(surface, source);
        feed.pacing = Some(Pacing::new(format, Instant::now()));
        feed
    }

    pub(in crate::workstation) fn apply_profile(&mut self, profile: Profile) {
        if let Some(pacing) = &mut self.pacing {
            pacing.governor.set_profile(profile);
            pacing.decision = pacing.governor.current_decision();
        }
    }

    /// Apply only this stream's explicit choices, preserving negotiated caps.
    pub fn set_choices(&mut self, choices: UserChoices) -> Result<(), CoordinatorError> {
        let pacing = self.pacing.as_mut().ok_or_else(stale)?;
        pacing.governor.set_choices(choices);
        pacing.decision = pacing.governor.current_decision();
        Ok(())
    }

    pub fn next_tick(&self) -> Result<Instant, CoordinatorError> {
        self.pacing
            .as_ref()
            .ok_or_else(stale)?
            .due(self.pending.is_some())
    }

    /// The caller supplies its local monotonic event-loop time. Never use a
    /// media timestamp or a peer's clock for scheduling. Only an authorized
    /// source can produce a frame. No worker or scheduler thread sleeps here.
    pub fn tick<P: WorkstationProvider>(
        &mut self,
        mut host: &mut Coordinator<P>,
        now: Instant,
        sample: Sample,
    ) -> Result<Tick, CoordinatorError> {
        self.run_tick_unlocked(&mut host, now, sample, MAX_BITRATE_KBPS)
    }

    pub(super) fn advance_paced_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
        bitrate: u32,
    ) -> Result<bool, CoordinatorError> {
        self.run_tick_unlocked(lock, Instant::now(), Sample::default(), bitrate)
            .map(|tick| tick.state == TickState::Picture)
    }

    fn run_tick_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
        now: Instant,
        sample: Sample,
        limit: u32,
    ) -> Result<Tick, CoordinatorError> {
        let result = self.scheduled_step_unlocked(lock, now, sample, limit);
        if result.is_err() {
            self.retire_locked(lock);
        }
        result
    }

    fn scheduled_step_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
        now: Instant,
        sample: Sample,
        limit: u32,
    ) -> Result<Tick, CoordinatorError> {
        let (polling, budget) = {
            let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
            if limit == 0 {
                return Err(stale());
            }
            self.validate_live(&mut host)?;
            let pacing = self.pacing.as_mut().ok_or_else(stale)?;
            pacing.record(now, sample)?;
            let polling = self.pending.is_some();
            let waiting = if polling {
                now < pacing.due(true)?
            } else {
                !pacing.begin(sample)?
            };
            if waiting {
                return Ok(Tick {
                    state: TickState::Waiting,
                    next_due: pacing.due(polling)?,
                    decision: pacing.decision,
                    service_time: None,
                });
            }
            (polling, pacing.decision.target_bitrate_kbps.min(limit))
        };
        let ready = self.drive_unlocked(lock, budget)?;
        let pacing = self.pacing.as_mut().ok_or_else(stale)?;
        pacing.poll_due = None;
        let (state, service_time) = if ready {
            (TickState::Picture, pacing.service)
        } else if self.pending.is_some() {
            pacing.poll_due = Some(
                now.checked_add(Duration::from_millis(1))
                    .ok_or_else(unavailable)?,
            );
            (TickState::Encoding, None)
        } else {
            (TickState::Idle, None)
        };
        if !polling && state != TickState::Idle {
            // A fresh capture interrupts any period of unchanged content.
            // Preserve a load decision unless we actually woke from idle.
            let wake = pacing
                .governor
                .wake(
                    now - pacing.origin,
                    Activity {
                        content_changed: true,
                        ..Activity::NONE
                    },
                )
                .map_err(|_| unavailable())?;
            if pacing.decision.action == CaptureAction::SkipDuplicate {
                pacing.decision = wake;
            }
        }
        Ok(Tick {
            state,
            next_due: pacing.due(self.pending.is_some())?,
            decision: pacing.decision,
            service_time,
        })
    }
}
