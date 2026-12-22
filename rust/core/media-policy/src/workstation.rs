//! Pure workload governor for the isolated Workstation Mode stream
//! (`docs/designs/32-workstation-mode.md` §5).
//!
//! Governs only the workstation stream's capture cadence, idle deduplication, and
//! video bitrate within negotiated hard caps and explicit user choices. Never alters
//! the default game path, applies global limiters, changes physical displays,
//! suspends unrelated processes, or embeds vendor policy.

pub mod app_video;
pub mod cadence;
pub mod playback;
pub mod window;

use std::fmt;
use std::time::Duration;

pub const MAX_FPS: u32 = 1_000;
pub const MAX_BITRATE_KBPS: u32 = 1_000_000;
pub const MAX_SAMPLE_GAP: Duration = Duration::from_secs(5);

const IDLE_DELAY_MS: [u64; 2] = [500, 250];
const IDLE_POLL_MS: [u64; 2] = [250, 500];

/// Resource-sharing profile for the isolated workstation stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    Balanced,
    ProtectLocalGaming,
    WorkstationPriority,
    Custom(CustomLimits),
}

/// Optional limits for [`Profile::Custom`]; only measured controls take effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CustomLimits {
    pub max_fps: Option<u32>,
    pub max_bitrate_kbps: Option<u32>,
    pub max_cpu_pct: Option<u8>,
    pub max_gpu_pct: Option<u8>,
}

/// Negotiated hard bounds for the isolated workstation stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiatedCaps {
    pub min_fps: u32,
    pub max_fps: u32,
    pub min_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub full_chroma: bool,
}

impl NegotiatedCaps {
    #[must_use]
    pub fn sanitized(self) -> Self {
        let max_fps = self.max_fps.clamp(1, MAX_FPS);
        let max_bitrate_kbps = self.max_bitrate_kbps.clamp(1, MAX_BITRATE_KBPS);
        Self {
            min_fps: self.min_fps.clamp(1, max_fps),
            max_fps,
            min_bitrate_kbps: self.min_bitrate_kbps.clamp(1, max_bitrate_kbps),
            max_bitrate_kbps,
            full_chroma: self.full_chroma,
        }
    }
}

/// Explicit user choices preserved without silent override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserChoices {
    pub max_fps: Option<u32>,
    pub max_bitrate_kbps: Option<u32>,
    pub lock_fps: bool,
    pub lock_bitrate: bool,
    pub allow_idle_dedup: bool,
    pub battery_saver: bool,
}

impl Default for UserChoices {
    fn default() -> Self {
        Self {
            max_fps: None,
            max_bitrate_kbps: None,
            lock_fps: false,
            lock_bitrate: false,
            allow_idle_dedup: true,
            battery_saver: false,
        }
    }
}

/// Measurement scope paired with a telemetry value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MetricScope {
    Host,
    WorkstationSession,
    WorkstationStream,
    #[default]
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measured<T> {
    pub value: T,
    pub scope: MetricScope,
}

/// Workstation activity that suppresses idle dedup and wakes immediately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub input: bool,
    pub content_changed: bool,
    pub video: bool,
}

impl Activity {
    pub const NONE: Self = Self {
        input: false,
        content_changed: false,
        video: false,
    };

    #[must_use]
    pub const fn any(self) -> bool {
        self.input || self.content_changed || self.video
    }
}

/// One measured telemetry sample for the isolated workstation stream.
///
/// `bandwidth_kbps`, `cpu_pct`, `gpu_pct`, `vram_pct`, and `ram_pct` report
/// measured consumption paired with [`MetricScope`], not available link
/// capacity. Custom CPU/GPU caps and [`ContentionCause::BandwidthCap`] act only
/// on scoped [`MetricScope::WorkstationStream`] or
/// [`MetricScope::WorkstationSession`] measurements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub frame_time_us: Option<u32>,
    pub frame_budget_us: Option<u32>,
    pub encoder_pressure_pct: Option<u8>,
    pub network_pressure_pct: Option<u8>,
    pub bandwidth_kbps: Option<Measured<u32>>,
    pub cpu_pct: Option<Measured<u8>>,
    pub gpu_pct: Option<Measured<u8>>,
    pub vram_pct: Option<Measured<u8>>,
    pub ram_pct: Option<Measured<u8>>,
    pub discontinuous: bool,
    pub activity: Activity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentionCause {
    EncoderPressure,
    FrameTime,
    NetworkPressure,
    BandwidthCap,
    CpuLimit,
    GpuLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionReason {
    Nominal,
    ContentionPending(ContentionCause),
    ContentionSteppedDown(ContentionCause),
    ContentionAtFloor(ContentionCause),
    HoldingHysteresis,
    RecoveryPending,
    RecoveredStepUp,
    IdleDeduplicated,
    WakeOnInput,
    WakeOnContentChange,
    WakeOnVideo,
    DiscontinuousMetrics,
    MetricsUnknown,
    RespectingExplicitChoice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureAction {
    Encode,
    SkipDuplicate,
}

/// Pure decision applying only to the isolated workstation stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub action: CaptureAction,
    pub target_fps: u32,
    pub capture_interval: Duration,
    pub target_bitrate_kbps: u32,
    pub throttle_step: u8,
    pub preserve_full_chroma: bool,
    pub preserve_native_resolution: bool,
    pub reason: DecisionReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GovernorError {
    NonMonotonicTime { last: Duration, observed: Duration },
}

impl fmt::Display for GovernorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::NonMonotonicTime { last, observed } = *self;
        write!(f, "non-monotonic time: {observed:?} < {last:?}")
    }
}

impl std::error::Error for GovernorError {}

#[derive(Clone, Copy)]
struct Tuning {
    max_step: u8,
    sustain: Duration,
    recovery: Duration,
    frame_pct: Option<(u32, u32)>,
    enc_pct: (u8, u8),
    net_pct: (u8, u8),
    fps_pcts: [u8; 4],
    bitrate_pcts: [u8; 4],
}

const fn tuning_for(profile: Profile) -> Tuning {
    let ms = Duration::from_millis;
    match profile {
        Profile::Balanced | Profile::Custom(_) => Tuning {
            max_step: 3,
            sustain: ms(1_500),
            recovery: ms(4_000),
            frame_pct: Some((110, 95)),
            enc_pct: (75, 55),
            net_pct: (70, 50),
            fps_pcts: [100, 75, 50, 25],
            bitrate_pcts: [100, 80, 60, 40],
        },
        Profile::ProtectLocalGaming => Tuning {
            max_step: 3,
            sustain: ms(750),
            recovery: ms(6_000),
            frame_pct: Some((105, 92)),
            enc_pct: (60, 45),
            net_pct: (60, 45),
            fps_pcts: [100, 65, 40, 20],
            bitrate_pcts: [100, 75, 50, 30],
        },
        Profile::WorkstationPriority => Tuning {
            max_step: 2,
            sustain: ms(2_500),
            recovery: ms(2_000),
            frame_pct: None,
            enc_pct: (90, 70),
            net_pct: (85, 65),
            fps_pcts: [100, 85, 70, 70],
            bitrate_pcts: [100, 85, 70, 70],
        },
    }
}

const CAUSE_COUNT: usize = 6;
const ALL_CAUSES: [ContentionCause; CAUSE_COUNT] = [
    ContentionCause::EncoderPressure,
    ContentionCause::FrameTime,
    ContentionCause::NetworkPressure,
    ContentionCause::BandwidthCap,
    ContentionCause::CpuLimit,
    ContentionCause::GpuLimit,
];

impl ContentionCause {
    const fn index(self) -> usize {
        match self {
            Self::EncoderPressure => 0,
            Self::FrameTime => 1,
            Self::NetworkPressure => 2,
            Self::BandwidthCap => 3,
            Self::CpuLimit => 4,
            Self::GpuLimit => 5,
        }
    }

    const fn bit(self) -> u8 {
        1u8 << self.index()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CauseSet(u8);

impl CauseSet {
    const EMPTY: Self = Self(0);

    const fn is_empty(self) -> bool {
        self.0 == 0
    }

    const fn contains(self, cause: ContentionCause) -> bool {
        (self.0 & cause.bit()) != 0
    }

    const fn contains_all(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    fn insert(&mut self, cause: ContentionCause) {
        self.0 |= cause.bit();
    }

    fn remove(&mut self, cause: ContentionCause) {
        self.0 &= !cause.bit();
    }

    fn first(self) -> Option<ContentionCause> {
        ALL_CAUSES.into_iter().find(|&c| self.contains(c))
    }
}

struct Classification {
    observed: CauseSet,
    contending: CauseSet,
    deadband: CauseSet,
    scopes: [Option<MetricScope>; CAUSE_COUNT],
}

/// Stateful pure workload governor for one isolated workstation stream.
#[derive(Clone, Debug)]
pub struct WorkstationGovernor {
    caps: NegotiatedCaps,
    profile: Profile,
    choices: UserChoices,
    last_time: Option<Duration>,
    last_sample_time: Option<Duration>,
    throttle_step: u8,
    active_causes: CauseSet,
    active_scopes: [Option<MetricScope>; CAUSE_COUNT],
    contention_since: [Option<Duration>; CAUSE_COUNT],
    pending_scopes: [Option<MetricScope>; CAUSE_COUNT],
    clear_since: Option<Duration>,
    idle_since: Option<Duration>,
    idle_dedup_active: bool,
}

impl WorkstationGovernor {
    #[must_use]
    pub fn new(caps: NegotiatedCaps, profile: Profile, choices: UserChoices) -> Self {
        Self {
            caps: caps.sanitized(),
            profile,
            choices,
            last_time: None,
            last_sample_time: None,
            throttle_step: 0,
            active_causes: CauseSet::EMPTY,
            active_scopes: [None; CAUSE_COUNT],
            contention_since: [None; CAUSE_COUNT],
            pending_scopes: [None; CAUSE_COUNT],
            clear_since: None,
            idle_since: None,
            idle_dedup_active: false,
        }
    }

    #[must_use]
    pub const fn caps(&self) -> NegotiatedCaps {
        self.caps
    }

    #[must_use]
    pub const fn profile(&self) -> Profile {
        self.profile
    }

    #[must_use]
    pub const fn choices(&self) -> UserChoices {
        self.choices
    }

    pub fn set_profile(&mut self, profile: Profile) {
        let old_profile = self.profile;
        let old_bw_cap = self.cap_max(false);
        self.profile = profile;
        let new_bw_cap = self.cap_max(false);
        let t = tuning_for(profile);

        if t.frame_pct.is_none() {
            self.clear_active_cause(ContentionCause::FrameTime);
        }
        if new_bw_cap > old_bw_cap || self.choices.lock_bitrate {
            self.clear_active_cause(ContentionCause::BandwidthCap);
        }
        let (old_cpu, old_gpu) = custom_pct_limits(old_profile);
        let (new_cpu, new_gpu) = custom_pct_limits(profile);
        if limit_removed_or_loosened(old_cpu, new_cpu) {
            self.clear_active_cause(ContentionCause::CpuLimit);
        }
        if limit_removed_or_loosened(old_gpu, new_gpu) {
            self.clear_active_cause(ContentionCause::GpuLimit);
        }

        self.throttle_step = if self.active_causes.is_empty() {
            0
        } else {
            self.throttle_step.min(t.max_step)
        };
        self.reset_contention_timers();
        self.clear_since = None;
    }

    pub fn set_choices(&mut self, choices: UserChoices) {
        let old_bw_cap = self.cap_max(false);
        let old_choices = self.choices;
        self.choices = choices;
        let new_bw_cap = self.cap_max(false);

        if !choices.allow_idle_dedup {
            self.idle_since = None;
            self.idle_dedup_active = false;
        }
        if choices.lock_fps && choices.lock_bitrate {
            self.throttle_step = 0;
            self.active_causes = CauseSet::EMPTY;
            self.active_scopes = [None; CAUSE_COUNT];
            self.reset_contention_timers();
            self.clear_since = None;
            return;
        }
        if choices.lock_bitrate || new_bw_cap > old_bw_cap {
            self.clear_active_cause(ContentionCause::BandwidthCap);
            self.clear_pending_cause(ContentionCause::BandwidthCap);
        } else if new_bw_cap != old_bw_cap {
            self.clear_pending_cause(ContentionCause::BandwidthCap);
            self.clear_since = None;
        }
        if self.active_causes.is_empty() {
            self.throttle_step = 0;
            self.clear_since = None;
        } else if old_choices.lock_fps != choices.lock_fps
            || old_choices.lock_bitrate != choices.lock_bitrate
        {
            self.clear_since = None;
        }
    }

    #[must_use]
    pub fn current_decision(&self) -> Decision {
        self.decision(if self.idle_dedup_active {
            DecisionReason::IdleDeduplicated
        } else {
            DecisionReason::Nominal
        })
    }

    /// Immediately wakes the workstation stream from idle deduplication on activity.
    pub fn wake(&mut self, now: Duration, activity: Activity) -> Result<Decision, GovernorError> {
        self.advance_time(now)?;
        if !activity.any() {
            return Ok(self.current_decision());
        }
        self.idle_since = None;
        let reason = if std::mem::replace(&mut self.idle_dedup_active, false) {
            wake_reason(activity)
        } else {
            DecisionReason::Nominal
        };
        Ok(self.decision(reason))
    }

    /// Processes one monotonic telemetry sample and returns the workstation decision.
    pub fn observe(&mut self, now: Duration, sample: Sample) -> Result<Decision, GovernorError> {
        self.advance_time(now)?;
        let gap = self
            .last_sample_time
            .replace(now)
            .map(|last| now.saturating_sub(last));
        let disc = sample.discontinuous || gap.is_some_and(|dt| dt > MAX_SAMPLE_GAP);
        let woke = self.update_idle(now, sample.activity, disc);
        let load = if disc {
            self.reset_contention_timers();
            self.clear_since = None;
            DecisionReason::DiscontinuousMetrics
        } else {
            self.update_load(now, sample)
        };
        let reason = woke.unwrap_or(if self.idle_dedup_active {
            DecisionReason::IdleDeduplicated
        } else {
            load
        });
        Ok(self.decision(reason))
    }

    fn advance_time(&mut self, now: Duration) -> Result<(), GovernorError> {
        if let Some(last) = self.last_time
            && now < last
        {
            return Err(GovernorError::NonMonotonicTime {
                last,
                observed: now,
            });
        }
        self.last_time = Some(now);
        Ok(())
    }

    fn reset_contention_timers(&mut self) {
        self.contention_since = [None; CAUSE_COUNT];
        self.pending_scopes = [None; CAUSE_COUNT];
    }

    fn clear_active_cause(&mut self, cause: ContentionCause) {
        self.active_causes.remove(cause);
        self.active_scopes[cause.index()] = None;
    }

    fn clear_pending_cause(&mut self, cause: ContentionCause) {
        let idx = cause.index();
        self.contention_since[idx] = None;
        self.pending_scopes[idx] = None;
    }

    fn all_active_causes_verified(&self, cls: &Classification) -> bool {
        if !cls.observed.contains_all(self.active_causes) {
            return false;
        }
        ALL_CAUSES.into_iter().all(|c| {
            !self.active_causes.contains(c)
                || self.active_scopes[c.index()] == cls.scopes[c.index()]
        })
    }

    fn update_idle(
        &mut self,
        now: Duration,
        activity: Activity,
        disc: bool,
    ) -> Option<DecisionReason> {
        if activity.any() {
            self.idle_since = None;
            return std::mem::replace(&mut self.idle_dedup_active, false)
                .then(|| wake_reason(activity));
        }
        if !self.choices.allow_idle_dedup {
            self.idle_since = None;
            self.idle_dedup_active = false;
            return None;
        }
        if disc {
            // A capture reset or sampling gap breaks evidence that the scene
            // stayed unchanged. Send a frame before counting idle time again.
            self.idle_dedup_active = false;
            self.idle_since = Some(now);
            return None;
        }
        let since = *self.idle_since.get_or_insert(now);
        let delay = Duration::from_millis(IDLE_DELAY_MS[usize::from(self.choices.battery_saver)]);
        if now.saturating_sub(since) >= delay {
            self.idle_dedup_active = true;
        }
        None
    }

    fn update_load(&mut self, now: Duration, s: Sample) -> DecisionReason {
        let t = tuning_for(self.profile);
        let cls = self.classify(s, t);
        if !cls.contending.is_empty() {
            self.clear_since = None;
            if self.choices.lock_fps && self.choices.lock_bitrate {
                self.reset_contention_timers();
                return DecisionReason::RespectingExplicitChoice;
            }
            let mut sustained = CauseSet::EMPTY;
            for cause in ALL_CAUSES {
                let idx = cause.index();
                if cls.contending.contains(cause) {
                    let scope = cls.scopes[idx];
                    if self.pending_scopes[idx] != scope {
                        self.contention_since[idx] = Some(now);
                        self.pending_scopes[idx] = scope;
                    }
                    let since = *self.contention_since[idx].get_or_insert(now);
                    if now.saturating_sub(since) >= t.sustain {
                        sustained.insert(cause);
                    }
                } else {
                    self.contention_since[idx] = None;
                    self.pending_scopes[idx] = None;
                }
            }
            let Some(cause) = sustained.first() else {
                return DecisionReason::ContentionPending(
                    cls.contending.first().expect("contending is non-empty"),
                );
            };
            for c in ALL_CAUSES {
                if sustained.contains(c) {
                    self.active_causes.insert(c);
                    self.active_scopes[c.index()] = cls.scopes[c.index()];
                }
            }
            return if self.throttle_step < t.max_step {
                self.throttle_step += 1;
                for c in ALL_CAUSES {
                    let idx = c.index();
                    if cls.contending.contains(c) {
                        self.contention_since[idx] = Some(now);
                        self.pending_scopes[idx] = cls.scopes[idx];
                    }
                }
                DecisionReason::ContentionSteppedDown(cause)
            } else {
                DecisionReason::ContentionAtFloor(cause)
            };
        }
        self.reset_contention_timers();
        if cls.observed.is_empty() {
            self.clear_since = None;
            return DecisionReason::MetricsUnknown;
        }
        if self.throttle_step == 0 {
            self.clear_since = None;
            self.active_causes = CauseSet::EMPTY;
            self.active_scopes = [None; CAUSE_COUNT];
            return DecisionReason::Nominal;
        }
        if !self.all_active_causes_verified(&cls) {
            self.clear_since = None;
            return DecisionReason::MetricsUnknown;
        }
        if !cls.deadband.is_empty() {
            self.clear_since = None;
            return DecisionReason::HoldingHysteresis;
        }
        let since = *self.clear_since.get_or_insert(now);
        if now.saturating_sub(since) < t.recovery {
            return DecisionReason::RecoveryPending;
        }
        self.throttle_step = self.throttle_step.saturating_sub(1);
        if self.throttle_step == 0 {
            self.active_causes = CauseSet::EMPTY;
            self.active_scopes = [None; CAUSE_COUNT];
            self.clear_since = None;
        } else {
            self.clear_since = Some(now);
        }
        DecisionReason::RecoveredStepUp
    }

    fn classify(&self, s: Sample, t: Tuning) -> Classification {
        let mut cls = Classification {
            observed: CauseSet::EMPTY,
            contending: CauseSet::EMPTY,
            deadband: CauseSet::EMPTY,
            scopes: [None; CAUSE_COUNT],
        };
        let mut record =
            |cause: ContentionCause, hi: bool, mid: bool, scope: Option<MetricScope>| {
                cls.observed.insert(cause);
                cls.scopes[cause.index()] = scope;
                if hi {
                    cls.contending.insert(cause);
                } else if mid {
                    cls.deadband.insert(cause);
                }
            };
        if let Some(v) = s.encoder_pressure_pct.map(|v| v.min(100)) {
            record(
                ContentionCause::EncoderPressure,
                v >= t.enc_pct.0,
                v > t.enc_pct.1,
                None,
            );
        }
        if let (Some((hi, lo)), Some(ft), Some(b)) =
            (t.frame_pct, s.frame_time_us, s.frame_budget_us)
            && b > 0
        {
            let lhs = u64::from(ft) * 100;
            record(
                ContentionCause::FrameTime,
                lhs > u64::from(b) * u64::from(hi),
                lhs > u64::from(b) * u64::from(lo),
                None,
            );
        }
        if let Some(v) = s.network_pressure_pct.map(|v| v.min(100)) {
            record(
                ContentionCause::NetworkPressure,
                v >= t.net_pct.0,
                v > t.net_pct.1,
                None,
            );
        }
        if !self.choices.lock_bitrate
            && let Some((bw, scope)) = scoped_workstation_metric(s.bandwidth_kbps)
        {
            let cap = self.cap_max(false);
            let clear_max = (u64::from(cap) * 90 / 100) as u32;
            record(
                ContentionCause::BandwidthCap,
                bw > cap,
                self.active_causes.contains(ContentionCause::BandwidthCap) && bw > clear_max,
                Some(scope),
            );
        }
        if let Profile::Custom(c) = self.profile {
            for (lim, raw, cause) in [
                (c.max_cpu_pct, s.cpu_pct, ContentionCause::CpuLimit),
                (c.max_gpu_pct, s.gpu_pct, ContentionCause::GpuLimit),
            ] {
                if let (Some(lim), Some((val, scope))) = (lim, scoped_workstation_metric(raw)) {
                    let (lim, val) = (lim.clamp(1, 100), val.min(100));
                    record(
                        cause,
                        val > lim,
                        lim < 100 && val > lim.saturating_sub(10),
                        Some(scope),
                    );
                }
            }
        }
        cls
    }

    fn cap_max(&self, is_fps: bool) -> u32 {
        let (min, max, choice, custom) = if is_fps {
            let c = match self.profile {
                Profile::Custom(l) => l.max_fps,
                _ => None,
            };
            (
                self.caps.min_fps,
                self.caps.max_fps,
                self.choices.max_fps,
                c,
            )
        } else {
            let c = match self.profile {
                Profile::Custom(l) => l.max_bitrate_kbps,
                _ => None,
            };
            (
                self.caps.min_bitrate_kbps,
                self.caps.max_bitrate_kbps,
                self.choices.max_bitrate_kbps,
                c,
            )
        };
        max.min(choice.unwrap_or(max))
            .min(custom.unwrap_or(max))
            .clamp(min, max)
    }

    fn step_bitrate(&self, step: u8) -> u32 {
        let max = self.cap_max(false);
        if self.choices.lock_bitrate {
            return max;
        }
        let pct = tuning_for(self.profile).bitrate_pcts[usize::from(step).min(3)];
        scale_clamped(max, self.caps.min_bitrate_kbps, pct)
    }

    fn target_bitrate(&self) -> u32 {
        self.step_bitrate(self.throttle_step)
    }

    fn decision(&self, reason: DecisionReason) -> Decision {
        let max_fps = self.cap_max(true);
        let target_fps = if self.choices.lock_fps {
            max_fps
        } else {
            let pct = tuning_for(self.profile).fps_pcts[usize::from(self.throttle_step).min(3)];
            scale_clamped(max_fps, self.caps.min_fps, pct)
        };
        let (action, capture_interval) = if self.idle_dedup_active {
            let ms = IDLE_POLL_MS[usize::from(self.choices.battery_saver)];
            (CaptureAction::SkipDuplicate, Duration::from_millis(ms))
        } else {
            (
                CaptureAction::Encode,
                Duration::from_nanos(1_000_000_000 / u64::from(target_fps.max(1))),
            )
        };
        Decision {
            action,
            target_fps,
            capture_interval,
            target_bitrate_kbps: self.target_bitrate(),
            throttle_step: self.throttle_step,
            preserve_full_chroma: self.caps.full_chroma,
            preserve_native_resolution: true,
            reason,
        }
    }
}

const fn custom_pct_limits(profile: Profile) -> (Option<u8>, Option<u8>) {
    match profile {
        Profile::Custom(c) => (c.max_cpu_pct, c.max_gpu_pct),
        _ => (None, None),
    }
}

fn limit_removed_or_loosened(old: Option<u8>, new: Option<u8>) -> bool {
    match (old, new) {
        (_, None) => true,
        (Some(o), Some(n)) => n.clamp(1, 100) > o.clamp(1, 100),
        (None, Some(_)) => false,
    }
}

fn scale_clamped(max: u32, min: u32, pct: u8) -> u32 {
    ((u64::from(max) * u64::from(pct) / 100) as u32).clamp(min, max)
}

fn scoped_workstation_metric<T: Copy>(metric: Option<Measured<T>>) -> Option<(T, MetricScope)> {
    metric.and_then(|m| {
        matches!(
            m.scope,
            MetricScope::WorkstationStream | MetricScope::WorkstationSession
        )
        .then_some((m.value, m.scope))
    })
}

const fn wake_reason(activity: Activity) -> DecisionReason {
    if activity.input {
        DecisionReason::WakeOnInput
    } else if activity.content_changed {
        DecisionReason::WakeOnContentChange
    } else {
        DecisionReason::WakeOnVideo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> NegotiatedCaps {
        NegotiatedCaps {
            min_fps: 15,
            max_fps: 60,
            min_bitrate_kbps: 2_000,
            max_bitrate_kbps: 20_000,
            full_chroma: true,
        }
    }

    fn active_sample() -> Sample {
        Sample {
            frame_time_us: Some(12_000),
            frame_budget_us: Some(16_667),
            encoder_pressure_pct: Some(30),
            network_pressure_pct: Some(20),
            bandwidth_kbps: Some(Measured {
                value: 8_000,
                scope: MetricScope::WorkstationStream,
            }),
            activity: Activity {
                content_changed: true,
                ..Activity::NONE
            },
            ..Sample::default()
        }
    }

    #[test]
    fn default_profile_is_balanced_and_preserves_negotiated_caps_and_chroma() {
        assert_eq!(Profile::default(), Profile::Balanced);
        let gov = WorkstationGovernor::new(caps(), Profile::default(), UserChoices::default());
        let d = gov.current_decision();
        assert_eq!(d.action, CaptureAction::Encode);
        assert_eq!(d.target_fps, 60);
        assert_eq!(d.target_bitrate_kbps, 20_000);
        assert_eq!(d.throttle_step, 0);
        assert!(d.preserve_full_chroma);
        assert!(d.preserve_native_resolution);
        assert_eq!(d.reason, DecisionReason::Nominal);
    }

    #[test]
    fn sustained_contention_steps_down_and_hysteresis_controls_recovery() {
        let mut gov = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let hot = Sample {
            encoder_pressure_pct: Some(85),
            ..active_sample()
        };

        let d0 = gov.observe(Duration::from_millis(0), hot).unwrap();
        assert_eq!(d0.throttle_step, 0);
        assert_eq!(
            d0.reason,
            DecisionReason::ContentionPending(ContentionCause::EncoderPressure)
        );
        let d1 = gov.observe(Duration::from_millis(1_000), hot).unwrap();
        assert_eq!(d1.throttle_step, 0);

        let d2 = gov.observe(Duration::from_millis(1_500), hot).unwrap();
        assert_eq!(d2.throttle_step, 1);
        assert_eq!(d2.target_fps, 45);
        assert_eq!(d2.target_bitrate_kbps, 16_000);
        assert_eq!(
            d2.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::EncoderPressure)
        );
        assert!(d2.preserve_full_chroma);

        let mid = Sample {
            encoder_pressure_pct: Some(65),
            ..active_sample()
        };
        let d3 = gov.observe(Duration::from_millis(5_000), mid).unwrap();
        assert_eq!(d3.throttle_step, 1);
        assert_eq!(d3.reason, DecisionReason::HoldingHysteresis);

        let clear = active_sample();
        let d4 = gov.observe(Duration::from_millis(6_000), clear).unwrap();
        assert_eq!(d4.throttle_step, 1);
        assert_eq!(d4.reason, DecisionReason::RecoveryPending);

        let d5 = gov.observe(Duration::from_millis(9_500), clear).unwrap();
        assert_eq!(d5.throttle_step, 1);
        assert_eq!(d5.reason, DecisionReason::RecoveryPending);

        let d6 = gov.observe(Duration::from_millis(10_000), clear).unwrap();
        assert_eq!(d6.throttle_step, 0);
        assert_eq!(d6.target_fps, 60);
        assert_eq!(d6.target_bitrate_kbps, 20_000);
        assert_eq!(d6.reason, DecisionReason::RecoveredStepUp);
    }

    #[test]
    fn protect_local_gaming_reacts_sooner_while_workstation_priority_ignores_frame_time() {
        let local_game_load = Sample {
            frame_time_us: Some(18_500),
            frame_budget_us: Some(16_667),
            encoder_pressure_pct: Some(40),
            ..active_sample()
        };

        let mut protect =
            WorkstationGovernor::new(caps(), Profile::ProtectLocalGaming, UserChoices::default());
        protect
            .observe(Duration::from_millis(0), local_game_load)
            .unwrap();
        let p = protect
            .observe(Duration::from_millis(750), local_game_load)
            .unwrap();
        assert_eq!(p.throttle_step, 1);
        assert_eq!(p.target_fps, 39);
        assert_eq!(
            p.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::FrameTime)
        );

        let mut priority =
            WorkstationGovernor::new(caps(), Profile::WorkstationPriority, UserChoices::default());
        priority
            .observe(Duration::from_millis(0), local_game_load)
            .unwrap();
        let w = priority
            .observe(Duration::from_millis(3_000), local_game_load)
            .unwrap();
        assert_eq!(w.throttle_step, 0);
        assert_eq!(w.target_fps, 60);
        assert_eq!(w.reason, DecisionReason::Nominal);
    }

    #[test]
    fn custom_profile_enforces_measured_limits_within_negotiated_caps() {
        let custom = CustomLimits {
            max_fps: Some(120),
            max_bitrate_kbps: Some(12_000),
            max_cpu_pct: Some(70),
            max_gpu_pct: Some(80),
        };
        let mut gov =
            WorkstationGovernor::new(caps(), Profile::Custom(custom), UserChoices::default());
        assert_eq!(gov.current_decision().target_fps, 60);
        assert_eq!(gov.current_decision().target_bitrate_kbps, 12_000);

        let unmeasured = Sample {
            cpu_pct: Some(Measured {
                value: 99,
                scope: MetricScope::Unavailable,
            }),
            gpu_pct: Some(Measured {
                value: 99,
                scope: MetricScope::Unavailable,
            }),
            activity: Activity {
                content_changed: true,
                ..Activity::NONE
            },
            ..Sample::default()
        };
        let d_unknown = gov.observe(Duration::from_millis(0), unmeasured).unwrap();
        assert_eq!(d_unknown.reason, DecisionReason::MetricsUnknown);
        assert_eq!(d_unknown.throttle_step, 0);

        // Global host utilization and unrelated VRAM/RAM metrics must never
        // trigger custom workstation CPU/GPU caps.
        let host_only = Sample {
            cpu_pct: Some(Measured {
                value: 95,
                scope: MetricScope::Host,
            }),
            gpu_pct: Some(Measured {
                value: 95,
                scope: MetricScope::Host,
            }),
            vram_pct: Some(Measured {
                value: 99,
                scope: MetricScope::WorkstationStream,
            }),
            ram_pct: Some(Measured {
                value: 99,
                scope: MetricScope::WorkstationSession,
            }),
            activity: Activity {
                content_changed: true,
                ..Activity::NONE
            },
            ..Sample::default()
        };
        let d_host0 = gov.observe(Duration::from_millis(100), host_only).unwrap();
        assert_eq!(d_host0.reason, DecisionReason::MetricsUnknown);
        assert_eq!(d_host0.throttle_step, 0);
        let d_host1 = gov
            .observe(Duration::from_millis(2_000), host_only)
            .unwrap();
        assert_eq!(d_host1.reason, DecisionReason::MetricsUnknown);
        assert_eq!(d_host1.throttle_step, 0);

        let host_with_healthy = Sample {
            cpu_pct: host_only.cpu_pct,
            gpu_pct: host_only.gpu_pct,
            vram_pct: host_only.vram_pct,
            ram_pct: host_only.ram_pct,
            ..active_sample()
        };
        gov.observe(Duration::from_millis(2_500), host_with_healthy)
            .unwrap();
        let d_host_nom = gov
            .observe(Duration::from_millis(4_500), host_with_healthy)
            .unwrap();
        assert_eq!(d_host_nom.reason, DecisionReason::Nominal);
        assert_eq!(d_host_nom.throttle_step, 0);

        let stream_gpu = Sample {
            gpu_pct: Some(Measured {
                value: 88,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(5_000), stream_gpu)
            .unwrap();
        let d = gov
            .observe(Duration::from_millis(6_500), stream_gpu)
            .unwrap();
        assert_eq!(d.throttle_step, 1);
        assert_eq!(
            d.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::GpuLimit)
        );
        assert_eq!(d.target_bitrate_kbps, 9_600);

        let mut gov_session =
            WorkstationGovernor::new(caps(), Profile::Custom(custom), UserChoices::default());
        let session_cpu = Sample {
            cpu_pct: Some(Measured {
                value: 85,
                scope: MetricScope::WorkstationSession,
            }),
            ..active_sample()
        };
        gov_session
            .observe(Duration::from_millis(0), session_cpu)
            .unwrap();
        let d_cpu = gov_session
            .observe(Duration::from_millis(1_500), session_cpu)
            .unwrap();
        assert_eq!(d_cpu.throttle_step, 1);
        assert_eq!(d_cpu.target_fps, 45);
        assert_eq!(d_cpu.target_bitrate_kbps, 9_600);
        assert_eq!(
            d_cpu.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::CpuLimit)
        );
    }

    #[test]
    fn explicit_user_choices_partial_locks_and_battery_saver_are_respected() {
        let locked = UserChoices {
            max_fps: Some(40),
            max_bitrate_kbps: Some(10_000),
            lock_fps: true,
            lock_bitrate: true,
            allow_idle_dedup: true,
            battery_saver: true,
        };
        let mut gov = WorkstationGovernor::new(caps(), Profile::ProtectLocalGaming, locked);
        let hot = Sample {
            encoder_pressure_pct: Some(98),
            ..active_sample()
        };
        let d = gov.observe(Duration::from_millis(0), hot).unwrap();
        assert_eq!(d.target_fps, 40);
        assert_eq!(d.target_bitrate_kbps, 10_000);
        assert_eq!(d.reason, DecisionReason::RespectingExplicitChoice);

        let d2 = gov.observe(Duration::from_millis(2_000), hot).unwrap();
        assert_eq!(d2.target_fps, 40);
        assert_eq!(d2.target_bitrate_kbps, 10_000);
        assert_eq!(d2.throttle_step, 0);

        let idle = Sample {
            activity: Activity::NONE,
            ..active_sample()
        };
        gov.observe(Duration::from_millis(2_100), idle).unwrap();
        let d_idle = gov.observe(Duration::from_millis(2_350), idle).unwrap();
        assert_eq!(d_idle.action, CaptureAction::SkipDuplicate);
        assert_eq!(d_idle.capture_interval, Duration::from_millis(500));
        assert_eq!(d_idle.target_bitrate_kbps, 10_000);
        assert_eq!(d_idle.reason, DecisionReason::IdleDeduplicated);

        let mut partial = WorkstationGovernor::new(
            caps(),
            Profile::Balanced,
            UserChoices {
                lock_fps: true,
                allow_idle_dedup: false,
                ..UserChoices::default()
            },
        );
        partial.observe(Duration::from_millis(0), hot).unwrap();
        let p = partial.observe(Duration::from_millis(1_500), hot).unwrap();
        assert_eq!(p.target_fps, 60);
        assert_eq!(p.target_bitrate_kbps, 16_000);
        let still_encode = partial.observe(Duration::from_millis(3_000), idle).unwrap();
        assert_eq!(still_encode.action, CaptureAction::Encode);
    }

    #[test]
    fn idle_dedup_wakes_immediately_on_input_content_change_or_video() {
        let cases = [
            (
                Activity {
                    input: true,
                    ..Activity::NONE
                },
                DecisionReason::WakeOnInput,
            ),
            (
                Activity {
                    content_changed: true,
                    ..Activity::NONE
                },
                DecisionReason::WakeOnContentChange,
            ),
            (
                Activity {
                    video: true,
                    ..Activity::NONE
                },
                DecisionReason::WakeOnVideo,
            ),
        ];

        for (activity, expected_reason) in cases {
            let mut gov =
                WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
            let idle = Sample {
                activity: Activity::NONE,
                ..active_sample()
            };
            assert_eq!(
                gov.observe(Duration::from_millis(0), idle).unwrap().action,
                CaptureAction::Encode
            );
            let d_idle = gov.observe(Duration::from_millis(500), idle).unwrap();
            assert_eq!(d_idle.action, CaptureAction::SkipDuplicate);
            assert_eq!(d_idle.reason, DecisionReason::IdleDeduplicated);

            let d_wake = gov.wake(Duration::from_millis(500), activity).unwrap();
            assert_eq!(d_wake.action, CaptureAction::Encode);
            assert_eq!(d_wake.target_fps, 60);
            assert_eq!(d_wake.reason, expected_reason);
        }
    }

    #[test]
    fn non_monotonic_time_is_rejected_without_mutating_state() {
        let mut gov = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        gov.observe(Duration::from_millis(1_000), active_sample())
            .unwrap();

        let err = gov
            .observe(Duration::from_millis(999), active_sample())
            .unwrap_err();
        assert_eq!(
            err,
            GovernorError::NonMonotonicTime {
                last: Duration::from_millis(1_000),
                observed: Duration::from_millis(999),
            }
        );

        let err_wake = gov
            .wake(
                Duration::from_millis(500),
                Activity {
                    input: true,
                    ..Activity::NONE
                },
            )
            .unwrap_err();
        assert_eq!(
            err_wake,
            GovernorError::NonMonotonicTime {
                last: Duration::from_millis(1_000),
                observed: Duration::from_millis(500),
            }
        );
    }

    #[test]
    fn idle_dedup_needs_new_evidence_after_capture_resets_or_missing_samples() {
        let mut governor =
            WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let idle = Sample {
            activity: Activity::NONE,
            ..Default::default()
        };
        governor.observe(Duration::ZERO, idle).unwrap();
        assert_eq!(
            governor
                .observe(Duration::from_secs(1), idle)
                .unwrap()
                .action,
            CaptureAction::SkipDuplicate
        );
        let reset = Sample {
            discontinuous: true,
            ..idle
        };
        assert_eq!(
            governor
                .observe(Duration::from_secs(2), reset)
                .unwrap()
                .action,
            CaptureAction::Encode
        );
        assert_eq!(
            governor
                .observe(Duration::from_secs(3), idle)
                .unwrap()
                .action,
            CaptureAction::SkipDuplicate
        );
        let after_gap = governor
            .observe(Duration::from_secs(4) + MAX_SAMPLE_GAP, idle)
            .unwrap();
        assert_eq!(after_gap.action, CaptureAction::Encode);
        assert_eq!(after_gap.reason, DecisionReason::DiscontinuousMetrics);
    }

    #[test]
    fn discontinuous_unknown_and_extreme_bounds_are_handled_safely() {
        let extreme_caps = NegotiatedCaps {
            min_fps: 0,
            max_fps: u32::MAX,
            min_bitrate_kbps: u32::MAX,
            max_bitrate_kbps: 0,
            full_chroma: false,
        };
        let mut gov = WorkstationGovernor::new(
            extreme_caps,
            Profile::Custom(CustomLimits {
                max_fps: Some(0),
                max_bitrate_kbps: Some(0),
                max_cpu_pct: Some(0),
                max_gpu_pct: Some(255),
            }),
            UserChoices::default(),
        );
        let initial = gov.current_decision();
        assert_eq!(initial.target_fps, 1);
        assert_eq!(initial.target_bitrate_kbps, 1);
        assert!(!initial.preserve_full_chroma);

        let weird = Sample {
            frame_time_us: Some(u32::MAX),
            frame_budget_us: Some(0),
            encoder_pressure_pct: Some(u8::MAX),
            activity: Activity {
                content_changed: true,
                ..Activity::NONE
            },
            ..Sample::default()
        };
        let d = gov.observe(Duration::MAX, weird).unwrap();
        assert_eq!(
            d.reason,
            DecisionReason::ContentionPending(ContentionCause::EncoderPressure)
        );

        let mut gov2 = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let hot = Sample {
            encoder_pressure_pct: Some(90),
            ..active_sample()
        };
        gov2.observe(Duration::from_millis(0), hot).unwrap();
        let d_disc = gov2
            .observe(
                Duration::from_millis(2_000),
                Sample {
                    discontinuous: true,
                    ..hot
                },
            )
            .unwrap();
        assert_eq!(d_disc.throttle_step, 0);
        assert_eq!(d_disc.reason, DecisionReason::DiscontinuousMetrics);

        gov2.observe(Duration::from_millis(2_500), hot).unwrap();
        let d_gap = gov2.observe(Duration::from_millis(10_000), hot).unwrap();
        assert_eq!(d_gap.throttle_step, 0);
        assert_eq!(d_gap.reason, DecisionReason::DiscontinuousMetrics);

        gov2.observe(Duration::from_millis(10_500), hot).unwrap();
        let stepped = gov2.observe(Duration::from_millis(12_000), hot).unwrap();
        assert_eq!(stepped.throttle_step, 1);
        let unknown = Sample {
            activity: Activity {
                content_changed: true,
                ..Activity::NONE
            },
            ..Sample::default()
        };
        let held = gov2
            .observe(Duration::from_millis(16_500), unknown)
            .unwrap();
        assert_eq!(held.throttle_step, 1);
        assert_eq!(held.reason, DecisionReason::MetricsUnknown);
    }

    #[test]
    fn bandwidth_cap_throttles_after_sustain_and_recovers_incrementally() {
        // Low actual stream throughput on a quiet desktop must not be conflated
        // with low available link capacity or block recovery from other causes.
        let mut gov = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let low_throughput = Sample {
            bandwidth_kbps: Some(Measured {
                value: 6_000,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(0), low_throughput)
            .unwrap();
        let quiet = gov
            .observe(Duration::from_millis(3_000), low_throughput)
            .unwrap();
        assert_eq!(quiet.throttle_step, 0);
        assert_eq!(quiet.target_fps, 60);
        assert_eq!(quiet.target_bitrate_kbps, 20_000);
        assert_eq!(quiet.reason, DecisionReason::Nominal);

        let hot_low_bw = Sample {
            encoder_pressure_pct: Some(85),
            ..low_throughput
        };
        gov.observe(Duration::from_millis(3_500), hot_low_bw)
            .unwrap();
        let enc_step = gov
            .observe(Duration::from_millis(5_000), hot_low_bw)
            .unwrap();
        assert_eq!(enc_step.throttle_step, 1);
        assert_eq!(
            enc_step.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::EncoderPressure)
        );
        gov.observe(Duration::from_millis(5_500), low_throughput)
            .unwrap();
        let enc_rec = gov
            .observe(Duration::from_millis(9_500), low_throughput)
            .unwrap();
        assert_eq!(enc_rec.throttle_step, 0);
        assert_eq!(enc_rec.target_bitrate_kbps, 20_000);
        assert_eq!(enc_rec.reason, DecisionReason::RecoveredStepUp);

        let host_bw = Sample {
            bandwidth_kbps: Some(Measured {
                value: 50_000,
                scope: MetricScope::Host,
            }),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(10_000), host_bw).unwrap();
        let host_ignored = gov.observe(Duration::from_millis(12_000), host_bw).unwrap();
        assert_eq!(host_ignored.throttle_step, 0);
        assert_eq!(host_ignored.reason, DecisionReason::Nominal);

        // Actual scoped workstation throughput exceeding the configured cap
        // throttles after sustain, holds hysteresis in deadband, and recovers.
        let custom = CustomLimits {
            max_bitrate_kbps: Some(12_000),
            ..CustomLimits::default()
        };
        let mut gov_cap =
            WorkstationGovernor::new(caps(), Profile::Custom(custom), UserChoices::default());
        let over_cap = Sample {
            bandwidth_kbps: Some(Measured {
                value: 14_000,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        let pending = gov_cap.observe(Duration::from_millis(0), over_cap).unwrap();
        assert_eq!(
            pending.reason,
            DecisionReason::ContentionPending(ContentionCause::BandwidthCap)
        );
        let step1 = gov_cap
            .observe(Duration::from_millis(1_500), over_cap)
            .unwrap();
        assert_eq!(step1.throttle_step, 1);
        assert_eq!(step1.target_bitrate_kbps, 9_600);
        assert_eq!(
            step1.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::BandwidthCap)
        );
        let step2 = gov_cap
            .observe(Duration::from_millis(3_000), over_cap)
            .unwrap();
        assert_eq!(step2.throttle_step, 2);
        assert_eq!(step2.target_bitrate_kbps, 7_200);

        let deadband_bw = Sample {
            bandwidth_kbps: Some(Measured {
                value: 11_500,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        let hold = gov_cap
            .observe(Duration::from_millis(7_000), deadband_bw)
            .unwrap();
        assert_eq!(hold.throttle_step, 2);
        assert_eq!(hold.reason, DecisionReason::HoldingHysteresis);

        let clear_bw = Sample {
            bandwidth_kbps: Some(Measured {
                value: 10_800,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        let rec_pending = gov_cap
            .observe(Duration::from_millis(7_500), clear_bw)
            .unwrap();
        assert_eq!(rec_pending.reason, DecisionReason::RecoveryPending);
        let rec1 = gov_cap
            .observe(Duration::from_millis(11_500), clear_bw)
            .unwrap();
        assert_eq!(rec1.throttle_step, 1);
        assert_eq!(rec1.target_bitrate_kbps, 9_600);
        assert_eq!(rec1.reason, DecisionReason::RecoveredStepUp);

        let rec0 = gov_cap
            .observe(Duration::from_millis(15_500), clear_bw)
            .unwrap();
        assert_eq!(rec0.throttle_step, 0);
        assert_eq!(rec0.target_bitrate_kbps, 12_000);
        assert_eq!(rec0.reason, DecisionReason::RecoveredStepUp);
    }

    #[test]
    fn missing_telemetry_and_metric_source_change_block_recovery() {
        let mut gov = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let hot_enc = Sample {
            encoder_pressure_pct: Some(85),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(0), hot_enc).unwrap();
        let stepped = gov.observe(Duration::from_millis(1_500), hot_enc).unwrap();
        assert_eq!(stepped.throttle_step, 1);

        // Unrelated healthy metrics must not allow stepping up when the
        // causing metric is missing.
        let unrelated_only = Sample {
            network_pressure_pct: Some(10),
            vram_pct: Some(Measured {
                value: 15,
                scope: MetricScope::WorkstationStream,
            }),
            ram_pct: Some(Measured {
                value: 20,
                scope: MetricScope::WorkstationStream,
            }),
            activity: Activity {
                content_changed: true,
                ..Activity::NONE
            },
            ..Sample::default()
        };
        for ms in [2_000, 6_000, 10_000] {
            let d = gov
                .observe(Duration::from_millis(ms), unrelated_only)
                .unwrap();
            assert_eq!(d.throttle_step, 1);
            assert_eq!(d.reason, DecisionReason::MetricsUnknown);
        }
        let d_pend = gov
            .observe(Duration::from_millis(10_500), active_sample())
            .unwrap();
        assert_eq!(d_pend.reason, DecisionReason::RecoveryPending);
        let d_not_yet = gov
            .observe(Duration::from_millis(14_000), active_sample())
            .unwrap();
        assert_eq!(d_not_yet.throttle_step, 1);
        assert_eq!(d_not_yet.reason, DecisionReason::RecoveryPending);
        let d_rec = gov
            .observe(Duration::from_millis(14_500), active_sample())
            .unwrap();
        assert_eq!(d_rec.throttle_step, 0);
        assert_eq!(d_rec.reason, DecisionReason::RecoveredStepUp);

        // Changing GPU metric scope mid-recovery (Host, Unavailable, different
        // workstation scope, or None) resets recovery and refuses to step up.
        let custom = CustomLimits {
            max_gpu_pct: Some(80),
            ..CustomLimits::default()
        };
        let mut gov_gpu =
            WorkstationGovernor::new(caps(), Profile::Custom(custom), UserChoices::default());
        let hot_gpu = Sample {
            gpu_pct: Some(Measured {
                value: 88,
                scope: MetricScope::WorkstationSession,
            }),
            ..active_sample()
        };
        gov_gpu.observe(Duration::from_millis(0), hot_gpu).unwrap();
        let d_gpu = gov_gpu
            .observe(Duration::from_millis(1_500), hot_gpu)
            .unwrap();
        assert_eq!(d_gpu.throttle_step, 1);
        assert_eq!(
            d_gpu.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::GpuLimit)
        );

        let clear_session_gpu = Sample {
            gpu_pct: Some(Measured {
                value: 50,
                scope: MetricScope::WorkstationSession,
            }),
            ..active_sample()
        };
        assert_eq!(
            gov_gpu
                .observe(Duration::from_millis(2_000), clear_session_gpu)
                .unwrap()
                .reason,
            DecisionReason::RecoveryPending
        );

        for (ms, gpu_pct) in [
            (
                5_000,
                Some(Measured {
                    value: 10,
                    scope: MetricScope::Host,
                }),
            ),
            (
                9_000,
                Some(Measured {
                    value: 10,
                    scope: MetricScope::Unavailable,
                }),
            ),
            (
                13_000,
                Some(Measured {
                    value: 10,
                    scope: MetricScope::WorkstationStream,
                }),
            ),
            (17_000, None),
        ] {
            let d = gov_gpu
                .observe(
                    Duration::from_millis(ms),
                    Sample {
                        gpu_pct,
                        ..active_sample()
                    },
                )
                .unwrap();
            assert_eq!(d.throttle_step, 1);
            assert_eq!(d.reason, DecisionReason::MetricsUnknown);
        }

        assert_eq!(
            gov_gpu
                .observe(Duration::from_millis(18_000), clear_session_gpu)
                .unwrap()
                .reason,
            DecisionReason::RecoveryPending
        );
        assert_eq!(
            gov_gpu
                .observe(Duration::from_millis(21_500), clear_session_gpu)
                .unwrap()
                .reason,
            DecisionReason::RecoveryPending
        );
        let recovered_gpu = gov_gpu
            .observe(Duration::from_millis(22_000), clear_session_gpu)
            .unwrap();
        assert_eq!(recovered_gpu.throttle_step, 0);
        assert_eq!(recovered_gpu.reason, DecisionReason::RecoveredStepUp);

        // Changing bandwidth scope during BandwidthCap recovery also blocks step-up.
        let mut gov_bw = WorkstationGovernor::new(
            caps(),
            Profile::Custom(CustomLimits {
                max_bitrate_kbps: Some(12_000),
                ..CustomLimits::default()
            }),
            UserChoices::default(),
        );
        let hot_bw = Sample {
            bandwidth_kbps: Some(Measured {
                value: 14_000,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        gov_bw.observe(Duration::from_millis(0), hot_bw).unwrap();
        assert_eq!(
            gov_bw
                .observe(Duration::from_millis(1_500), hot_bw)
                .unwrap()
                .throttle_step,
            1
        );
        for (ms, bw) in [
            (
                5_500,
                Some(Measured {
                    value: 8_000,
                    scope: MetricScope::WorkstationSession,
                }),
            ),
            (
                9_500,
                Some(Measured {
                    value: 8_000,
                    scope: MetricScope::Host,
                }),
            ),
            (13_500, None),
        ] {
            let d = gov_bw
                .observe(
                    Duration::from_millis(ms),
                    Sample {
                        bandwidth_kbps: bw,
                        ..active_sample()
                    },
                )
                .unwrap();
            assert_eq!(d.throttle_step, 1);
            assert_eq!(d.reason, DecisionReason::MetricsUnknown);
        }
        gov_bw
            .observe(Duration::from_millis(14_000), active_sample())
            .unwrap();
        let rec_bw = gov_bw
            .observe(Duration::from_millis(18_000), active_sample())
            .unwrap();
        assert_eq!(rec_bw.throttle_step, 0);
        assert_eq!(rec_bw.reason, DecisionReason::RecoveredStepUp);
    }

    #[test]
    fn multiple_congestion_causes_and_sustained_bandwidth_pressure_at_floor() {
        let custom = CustomLimits {
            max_bitrate_kbps: Some(10_000),
            ..CustomLimits::default()
        };
        let mut gov =
            WorkstationGovernor::new(caps(), Profile::Custom(custom), UserChoices::default());
        let over_bw = Some(Measured {
            value: 12_000,
            scope: MetricScope::WorkstationStream,
        });
        let both = Sample {
            encoder_pressure_pct: Some(85),
            bandwidth_kbps: over_bw,
            ..active_sample()
        };
        assert_eq!(
            gov.observe(Duration::from_millis(0), both).unwrap().reason,
            DecisionReason::ContentionPending(ContentionCause::EncoderPressure)
        );
        let s1 = gov.observe(Duration::from_millis(1_500), both).unwrap();
        assert_eq!(s1.throttle_step, 1);
        assert_eq!(s1.target_bitrate_kbps, 8_000);
        assert_eq!(
            s1.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::EncoderPressure)
        );

        // Encoder clears while bandwidth overshoot persists down to floor and
        // stays at ContentionAtFloor without flickering back to pending.
        let bw_only = Sample {
            bandwidth_kbps: over_bw,
            ..active_sample()
        };
        assert_eq!(
            gov.observe(Duration::from_millis(2_000), bw_only)
                .unwrap()
                .reason,
            DecisionReason::ContentionPending(ContentionCause::BandwidthCap)
        );
        let s2 = gov.observe(Duration::from_millis(3_000), bw_only).unwrap();
        assert_eq!(s2.throttle_step, 2);
        assert_eq!(s2.target_bitrate_kbps, 6_000);
        assert_eq!(
            s2.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::BandwidthCap)
        );
        let s3 = gov.observe(Duration::from_millis(4_500), bw_only).unwrap();
        assert_eq!(s3.throttle_step, 3);
        assert_eq!(s3.target_fps, 15);
        assert_eq!(s3.target_bitrate_kbps, 4_000);
        assert_eq!(
            s3.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::BandwidthCap)
        );
        assert_eq!(
            gov.observe(Duration::from_millis(5_500), bw_only)
                .unwrap()
                .reason,
            DecisionReason::ContentionPending(ContentionCause::BandwidthCap)
        );
        for ms in [6_000, 6_500, 7_000] {
            let floor = gov.observe(Duration::from_millis(ms), bw_only).unwrap();
            assert_eq!(floor.throttle_step, 3);
            assert_eq!(floor.target_bitrate_kbps, 4_000);
            assert_eq!(
                floor.reason,
                DecisionReason::ContentionAtFloor(ContentionCause::BandwidthCap)
            );
        }

        // Bandwidth clears, but EncoderPressure also contributed and is now missing.
        let bw_clear_enc_missing = Sample {
            encoder_pressure_pct: None,
            ..active_sample()
        };
        for ms in [8_000, 12_000] {
            let d = gov
                .observe(Duration::from_millis(ms), bw_clear_enc_missing)
                .unwrap();
            assert_eq!(d.throttle_step, 3);
            assert_eq!(d.reason, DecisionReason::MetricsUnknown);
        }

        // Both active causes observed clear -> incremental step-up to step 0.
        assert_eq!(
            gov.observe(Duration::from_millis(12_500), active_sample())
                .unwrap()
                .reason,
            DecisionReason::RecoveryPending
        );
        let r2 = gov
            .observe(Duration::from_millis(16_500), active_sample())
            .unwrap();
        assert_eq!(r2.throttle_step, 2);
        assert_eq!(r2.reason, DecisionReason::RecoveredStepUp);
        let r1 = gov
            .observe(Duration::from_millis(20_500), active_sample())
            .unwrap();
        assert_eq!(r1.throttle_step, 1);
        assert_eq!(r1.reason, DecisionReason::RecoveredStepUp);
        let r0 = gov
            .observe(Duration::from_millis(24_500), active_sample())
            .unwrap();
        assert_eq!(r0.throttle_step, 0);
        assert_eq!(r0.target_bitrate_kbps, 10_000);
        assert_eq!(r0.reason, DecisionReason::RecoveredStepUp);

        // Non-overlapping cause handoff must not borrow an earlier cause's sustain timer.
        let mut gov_handoff =
            WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let hot_enc = Sample {
            encoder_pressure_pct: Some(85),
            ..active_sample()
        };
        let hot_net = Sample {
            network_pressure_pct: Some(85),
            ..active_sample()
        };
        gov_handoff
            .observe(Duration::from_millis(0), hot_enc)
            .unwrap();
        gov_handoff
            .observe(Duration::from_millis(1_000), hot_enc)
            .unwrap();
        let handed = gov_handoff
            .observe(Duration::from_millis(1_500), hot_net)
            .unwrap();
        assert_eq!(handed.throttle_step, 0);
        assert_eq!(
            handed.reason,
            DecisionReason::ContentionPending(ContentionCause::NetworkPressure)
        );
        let net_step = gov_handoff
            .observe(Duration::from_millis(3_000), hot_net)
            .unwrap();
        assert_eq!(net_step.throttle_step, 1);
        assert_eq!(
            net_step.reason,
            DecisionReason::ContentionSteppedDown(ContentionCause::NetworkPressure)
        );
    }

    #[test]
    fn profile_and_choice_changes_leave_no_stale_caps_or_throttles() {
        let custom = CustomLimits {
            max_fps: Some(30),
            max_bitrate_kbps: Some(8_000),
            max_cpu_pct: None,
            max_gpu_pct: Some(50),
        };
        let mut gov =
            WorkstationGovernor::new(caps(), Profile::Custom(custom), UserChoices::default());
        let hot_gpu = Sample {
            gpu_pct: Some(Measured {
                value: 70,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(0), hot_gpu).unwrap();
        let d = gov.observe(Duration::from_millis(1_500), hot_gpu).unwrap();
        assert_eq!(d.throttle_step, 1);
        assert_eq!(d.target_fps, 22);
        assert_eq!(d.target_bitrate_kbps, 6_400);

        gov.set_profile(Profile::Balanced);
        let after_balanced = gov.current_decision();
        assert_eq!(after_balanced.throttle_step, 0);
        assert_eq!(after_balanced.target_fps, 60);
        assert_eq!(after_balanced.target_bitrate_kbps, 20_000);

        // Switching from Balanced (throttled on FrameTime) to WorkstationPriority
        // (which ignores FrameTime) clears the stale FrameTime throttle.
        let mut gov_ft =
            WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let slow_frame = Sample {
            frame_time_us: Some(19_000),
            frame_budget_us: Some(16_667),
            ..active_sample()
        };
        gov_ft
            .observe(Duration::from_millis(0), slow_frame)
            .unwrap();
        assert_eq!(
            gov_ft
                .observe(Duration::from_millis(1_500), slow_frame)
                .unwrap()
                .throttle_step,
            1
        );
        gov_ft.set_profile(Profile::WorkstationPriority);
        assert_eq!(gov_ft.current_decision().throttle_step, 0);
        assert_eq!(gov_ft.current_decision().target_fps, 60);

        // Switching ProtectLocalGaming (step 3) to WorkstationPriority clamps to step 2.
        let mut gov_clamp =
            WorkstationGovernor::new(caps(), Profile::ProtectLocalGaming, UserChoices::default());
        let hot_enc = Sample {
            encoder_pressure_pct: Some(95),
            ..active_sample()
        };
        for ms in [0, 750, 1_500, 2_250] {
            gov_clamp
                .observe(Duration::from_millis(ms), hot_enc)
                .unwrap();
        }
        assert_eq!(gov_clamp.current_decision().throttle_step, 3);
        gov_clamp.set_profile(Profile::WorkstationPriority);
        let clamped = gov_clamp.current_decision();
        assert_eq!(clamped.throttle_step, 2);
        assert_eq!(clamped.target_fps, 42);
        assert_eq!(clamped.target_bitrate_kbps, 14_000);

        // Raising choices.max_bitrate_kbps clears a stale BandwidthCap throttle
        // and immediately restores the higher ceiling.
        let mut gov_choices = WorkstationGovernor::new(
            caps(),
            Profile::Balanced,
            UserChoices {
                max_bitrate_kbps: Some(8_000),
                ..UserChoices::default()
            },
        );
        let bw_10k = Sample {
            bandwidth_kbps: Some(Measured {
                value: 10_000,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        gov_choices
            .observe(Duration::from_millis(0), bw_10k)
            .unwrap();
        let bw_step = gov_choices
            .observe(Duration::from_millis(1_500), bw_10k)
            .unwrap();
        assert_eq!(bw_step.throttle_step, 1);
        assert_eq!(bw_step.target_bitrate_kbps, 6_400);

        gov_choices.set_choices(UserChoices {
            max_bitrate_kbps: None,
            ..UserChoices::default()
        });
        let lifted = gov_choices.current_decision();
        assert_eq!(lifted.throttle_step, 0);
        assert_eq!(lifted.target_bitrate_kbps, 20_000);

        gov_choices.set_choices(UserChoices {
            max_fps: Some(30),
            max_bitrate_kbps: Some(10_000),
            ..UserChoices::default()
        });
        assert_eq!(gov_choices.current_decision().target_fps, 30);
        assert_eq!(gov_choices.current_decision().target_bitrate_kbps, 10_000);
        gov_choices.set_choices(UserChoices::default());
        assert_eq!(gov_choices.current_decision().target_fps, 60);
        assert_eq!(gov_choices.current_decision().target_bitrate_kbps, 20_000);
    }

    #[test]
    fn lock_semantics_preserve_locked_axis_and_handle_dynamic_toggles() {
        let mut gov = WorkstationGovernor::new(
            caps(),
            Profile::Balanced,
            UserChoices {
                lock_bitrate: true,
                ..UserChoices::default()
            },
        );
        let over_bw = Sample {
            bandwidth_kbps: Some(Measured {
                value: 25_000,
                scope: MetricScope::WorkstationStream,
            }),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(0), over_bw).unwrap();
        let bw_ignored = gov.observe(Duration::from_millis(1_500), over_bw).unwrap();
        assert_eq!(bw_ignored.throttle_step, 0);
        assert_eq!(bw_ignored.target_fps, 60);
        assert_eq!(bw_ignored.target_bitrate_kbps, 20_000);
        assert_eq!(bw_ignored.reason, DecisionReason::Nominal);

        let hot_enc = Sample {
            encoder_pressure_pct: Some(85),
            ..active_sample()
        };
        gov.observe(Duration::from_millis(2_000), hot_enc).unwrap();
        let fps_step = gov.observe(Duration::from_millis(3_500), hot_enc).unwrap();
        assert_eq!(fps_step.throttle_step, 1);
        assert_eq!(fps_step.target_fps, 45);
        assert_eq!(fps_step.target_bitrate_kbps, 20_000);

        // Enabling both locks dynamically clears the throttle immediately.
        gov.set_choices(UserChoices {
            lock_fps: true,
            lock_bitrate: true,
            ..UserChoices::default()
        });
        let both_locked = gov.current_decision();
        assert_eq!(both_locked.throttle_step, 0);
        assert_eq!(both_locked.target_fps, 60);
        assert_eq!(both_locked.target_bitrate_kbps, 20_000);

        // Enabling lock_bitrate dynamically when BandwidthCap was the sole cause
        // clears the stale throttle instead of leaving FPS stuck.
        let mut gov_bw =
            WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        gov_bw.observe(Duration::from_millis(0), over_bw).unwrap();
        assert_eq!(
            gov_bw
                .observe(Duration::from_millis(1_500), over_bw)
                .unwrap()
                .throttle_step,
            1
        );
        gov_bw.set_choices(UserChoices {
            lock_bitrate: true,
            ..UserChoices::default()
        });
        assert_eq!(gov_bw.current_decision().throttle_step, 0);
        assert_eq!(gov_bw.current_decision().target_fps, 60);
        assert_eq!(gov_bw.current_decision().target_bitrate_kbps, 20_000);
    }

    #[test]
    fn strict_monotonic_time_and_discontinuity_across_wake_and_observe() {
        let input = Activity {
            input: true,
            ..Activity::NONE
        };

        // Wake establishes monotonic clock; earlier observe fails without
        // mutating state, and first real observe is not falsely discontinuous.
        let mut gov = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        gov.wake(Duration::from_millis(2_000), input).unwrap();
        assert_eq!(
            gov.observe(Duration::from_millis(1_999), active_sample())
                .unwrap_err(),
            GovernorError::NonMonotonicTime {
                last: Duration::from_millis(2_000),
                observed: Duration::from_millis(1_999),
            }
        );
        let first_obs = gov
            .observe(Duration::from_millis(10_000), active_sample())
            .unwrap();
        assert_eq!(first_obs.reason, DecisionReason::Nominal);

        // Intervening wake() must not mask an observe() telemetry gap > MAX_SAMPLE_GAP.
        let mut gov_gap =
            WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let hot = Sample {
            encoder_pressure_pct: Some(90),
            ..active_sample()
        };
        assert_eq!(
            gov_gap
                .observe(Duration::from_millis(0), hot)
                .unwrap()
                .reason,
            DecisionReason::ContentionPending(ContentionCause::EncoderPressure)
        );
        gov_gap.wake(Duration::from_millis(4_000), input).unwrap();
        let after_wake_gap = gov_gap.observe(Duration::from_millis(6_000), hot).unwrap();
        assert_eq!(after_wake_gap.throttle_step, 0);
        assert_eq!(after_wake_gap.reason, DecisionReason::DiscontinuousMetrics);
        assert_eq!(
            gov_gap
                .wake(Duration::from_millis(5_999), input)
                .unwrap_err(),
            GovernorError::NonMonotonicTime {
                last: Duration::from_millis(6_000),
                observed: Duration::from_millis(5_999),
            }
        );

        // Intervening no-op wake() must not mask idle dedup telemetry gaps, and
        // backward wake() must leave idle_dedup_active untouched.
        let mut gov_idle =
            WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let idle = Sample {
            activity: Activity::NONE,
            ..active_sample()
        };
        gov_idle.observe(Duration::from_millis(0), idle).unwrap();
        assert_eq!(
            gov_idle
                .observe(Duration::from_millis(500), idle)
                .unwrap()
                .action,
            CaptureAction::SkipDuplicate
        );
        assert_eq!(
            gov_idle
                .wake(Duration::from_millis(499), input)
                .unwrap_err(),
            GovernorError::NonMonotonicTime {
                last: Duration::from_millis(500),
                observed: Duration::from_millis(499),
            }
        );
        assert_eq!(
            gov_idle.current_decision().action,
            CaptureAction::SkipDuplicate
        );
        assert_eq!(
            gov_idle
                .wake(Duration::from_millis(4_000), Activity::NONE)
                .unwrap()
                .action,
            CaptureAction::SkipDuplicate
        );
        let disc_idle = gov_idle
            .observe(Duration::from_millis(6_000), idle)
            .unwrap();
        assert_eq!(disc_idle.action, CaptureAction::Encode);
        assert_eq!(disc_idle.reason, DecisionReason::DiscontinuousMetrics);
        assert_eq!(
            gov_idle
                .observe(Duration::from_millis(6_400), idle)
                .unwrap()
                .action,
            CaptureAction::Encode
        );
        assert_eq!(
            gov_idle
                .observe(Duration::from_millis(6_500), idle)
                .unwrap()
                .action,
            CaptureAction::SkipDuplicate
        );
    }

    #[test]
    fn unthrottled_moderate_load_reports_nominal_not_holding_hysteresis() {
        let mut gov = WorkstationGovernor::new(caps(), Profile::Balanced, UserChoices::default());
        let moderate = Sample {
            frame_time_us: Some(16_667),
            frame_budget_us: Some(16_667),
            encoder_pressure_pct: Some(65),
            ..active_sample()
        };
        let d = gov.observe(Duration::from_millis(0), moderate).unwrap();
        assert_eq!(d.throttle_step, 0);
        assert_eq!(d.reason, DecisionReason::Nominal);
    }
}
