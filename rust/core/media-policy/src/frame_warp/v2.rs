//! Frame Warp 2 on the host: what a client gets on top of the calibrator's model, tags and
//! HUD mask.
//!
//! A [`V2State`] lives in the [`FrameWarpHost`] while Frame Warp is on: a version 2 request
//! (`rubylight_protocol::frame_warp_v2::RequestV2`) makes it, a stop drops it, and a version 1
//! request changes nothing (the host does not run Frame Warp 1). It learns from what the host
//! already has (the measured moves, the HUD masks, the mouse and stick history) and the gyro
//! pad's motion packets:
//!
//! - fast fits of each kind of input ([`super::rls`]) and of the field of view
//!   ([`super::lens_fast`]), which give the client a locked model as soon as they lock, before
//!   the calibrator does: that model's gains, curve and lags, the calibrator's for each kind it
//!   has locked, under the request's limit of the shift; the tags then count by that model's
//!   lags and carry its generation;
//! - the gyro's gain and yaw axis ([`super::gyro`]);
//! - the camera confidence and its state machine ([`super::confidence`]);
//! - and with every frame's tags one [`FrameWarpV2Meta`] (0x5549, [`FrameWarpHost::take_meta`]).
//!
//! What it learned is kept for the game's next stream as a [`PriorV2`].

use std::collections::VecDeque;

use rubylight_protocol::frame_warp::{MAX_GAIN, MODEL_BYTES, Mask, Model};
use rubylight_protocol::frame_warp_v2::{
    DEFAULT_EDGE_FADE, DEFAULT_HUD_GUARD, FrameWarpV2Meta, META_BYTES, RequestV2, meta_flags,
    to_unit16,
};

use super::calibrate::{CHUNK_US, MAX_OFFSET};
use super::confidence::{Confidence, HudStability, Scene};
use super::gyro::{GyroHistory, YawChoice};
use super::history::{InputHistory, StickIntegralScratch};
use super::lens::Turn;
use super::lens_fast::LensFast;
use super::rls::{Kind, Rls, RlsFit};
use super::rls_joint::JointStickGyro;
use super::{FrameWarpHost, Motion};

mod prior;

pub(super) use prior::GyroPrior;
pub use prior::PriorV2;
use prior::Warm;

/// Moves whose estimate is less sure than this are left out, as the calibrator leaves them out.
const MIN_CONFIDENCE: f32 = 0.35;
/// Encoded metas kept for the control loop; older ones go (unreliable anyway).
const PENDING_METAS: usize = 8;
/// A model is sent again when a gain moves by this fraction, the lag by this much or the focal
/// length by this fraction (the calibrator's thresholds).
const GAIN_CHANGE: f32 = 0.02;
const LAG_CHANGE_US: u32 = 3_000;
const FOCAL_CHANGE: f32 = 0.03;
/// How far the camera's rate moves toward each chunk's.
const OMEGA_RATE: f64 = 0.5;
/// The HUD mask counts as soft-edged while its steadiness is under this.
const HUD_STEADY: f32 = 0.9;

/// Measured moves summed until they span [`CHUNK_US`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Chunk {
    t0_us: u64,
    t1_us: u64,
    dx: f64,
    dy: f64,
}

/// Completed chunk staged for off-lock learning inside [`super::FitJob`].
#[derive(Clone, Copy, Debug)]
pub(super) struct PendingChunk {
    chunk: Chunk,
    focal: f64,
    cursor_paused: bool,
}

/// Fast learners whose heavy per-chunk work runs either inline or off-lock in [`super::FitJob`].
#[derive(Clone, Debug)]
pub(super) struct V2Learners {
    pub(super) yaw: YawChoice,
    mouse: Rls,
    stick: Rls,
    /// The gyro's fits with the yaw from the packets' y and z axes.
    gyro_fit: [Rls; 2],
    /// Joint stick + gyro fits (yaw from y and z) for simultaneous right-stick + gyro play.
    joint_sg: [JointStickGyro; 2],
    pub(super) lens: LensFast,
    /// The camera's yaw and pitch rate, radians per second, smoothed.
    omega: [f64; 2],
    /// Picture pixels per thumbnail pixel, x and y.
    pub(super) scale: [f64; 2],
    /// Thumbnail dimensions in thumbnail pixels, x and y.
    pub(super) thumb: [f64; 2],
    gyro_pad: bool,
}

const LAG_COUNT: usize = (super::calibrate::MAX_LAG_US / super::rls::LAG_STEP_US) as usize + 1;

fn stick_curve_index(deadzone: f32, exponent: f32) -> Option<usize> {
    super::rls::STICK_CURVES
        .iter()
        .position(|&(d, e)| d.to_bits() == deadzone.to_bits() && e.to_bits() == exponent.to_bits())
}

/// Snapshot of staged Frame Warp 2 work executed outside `FrameWarpHost` lock.
#[derive(Debug)]
pub(super) struct V2FitInput {
    pub(super) learners: V2Learners,
    pub(super) gyro: GyroHistory,
    pub(super) sent: Option<(Model, u64, u64)>,
    pub(super) chunks: Vec<PendingChunk>,
    pub(super) max_at_us: Option<u64>,
    stick_scratch: StickIntegralScratch,
    checks: Vec<([f64; 2], [f64; 2], u64)>,
}

/// Finished Frame Warp 2 work merged back into [`V2State`] under lock.
#[derive(Debug)]
pub(super) struct V2FitOutput {
    learners: V2Learners,
    chunks: Vec<PendingChunk>,
    checks: Vec<([f64; 2], [f64; 2], u64)>,
    max_at_us: Option<u64>,
    stick_scratch: StickIntegralScratch,
}

impl V2FitInput {
    pub(super) fn earliest_input_us(&self) -> Option<u64> {
        let earliest_chunk = self
            .chunks
            .iter()
            .map(|pending| pending.chunk.t0_us)
            .min()?;
        let max_lag = super::calibrate::MAX_LAG_US
            .max(self.sent.map_or(0, |(_, ml, sl)| ml.max(sl)))
            .max(self.learners.gyro_locked_fit().map_or(0, |f| f.lag_us));
        Some(earliest_chunk.saturating_sub(max_lag))
    }

    pub(super) fn run(mut self, history: &InputHistory) -> V2FitOutput {
        self.checks.clear();
        self.checks.reserve(self.chunks.len());
        for &pending in &self.chunks {
            if let Some(check) = self.learners.feed(
                pending.chunk,
                history,
                &self.gyro,
                self.sent,
                pending.focal,
                pending.cursor_paused,
                &mut self.stick_scratch,
            ) {
                self.checks.push(check);
            }
        }
        self.chunks.clear();
        V2FitOutput {
            learners: self.learners,
            chunks: self.chunks,
            checks: self.checks,
            max_at_us: self.max_at_us,
            stick_scratch: self.stick_scratch,
        }
    }
}

/// Lightweight `Copy` view of [`V2Learners`] kept on [`V2State`] while the full learners are
/// checked out in an off-lock [`super::FitJob`], avoiding a ~200 KiB clone every chunk.
#[derive(Clone, Copy, Debug)]
struct LearnersSnapshot {
    scale: [f64; 2],
    thumb: [f64; 2],
    omega: [f64; 2],
    yaw_z: bool,
    yaw_decided: bool,
    mouse_locked: Option<RlsFit>,
    stick_locked: Option<RlsFit>,
    gyro_locked: Option<RlsFit>,
    gyro_fit: Option<RlsFit>,
    any_warm: bool,
    warm_locked: bool,
    best_fit: f64,
}

impl LearnersSnapshot {
    fn from_learners(l: &V2Learners) -> Self {
        Self {
            scale: l.scale,
            thumb: l.thumb,
            omega: l.omega,
            yaw_z: l.yaw.yaw_z(),
            yaw_decided: l.yaw.decided(),
            mouse_locked: l.mouse.locked_fit(),
            stick_locked: l.stick_locked_fit(),
            gyro_locked: l.gyro_locked_fit(),
            gyro_fit: l.gyro_rls().fit(),
            any_warm: l.any_warm(),
            warm_locked: l.warm_locked(),
            best_fit: l.best_fit(),
        }
    }

    fn any_locked(&self) -> bool {
        self.mouse_locked.is_some() || self.stick_locked.is_some() || self.gyro_locked.is_some()
    }
}

/// Frame Warp 2's state (see the module documentation).
#[derive(Debug)]
pub struct V2State {
    request: RequestV2,
    gyro: GyroHistory,
    /// `None` only while checked out in an active [`super::FitJob`]; rebuilt cleanly from
    /// [`Self::snapshot`] if a job is dropped or discarded on epoch mismatch.
    learners: Option<V2Learners>,
    snapshot: LearnersSnapshot,
    pending_omega_zero: bool,
    stick_scratch: StickIntegralScratch,
    reusable_checks: Vec<([f64; 2], [f64; 2], u64)>,
    confidence: Confidence,
    hud: HudStability,
    chunk: Option<Chunk>,
    pending_chunks: Vec<PendingChunk>,
    pending_at_us: Option<u64>,
    /// The generation of the last model sent to this client.
    generation: u16,
    /// That model and the lags of mouse and pad its tags count by.
    sent: Option<(Model, u64, u64)>,
    /// Send the model whatever it is (a request).
    force: bool,
    metas: VecDeque<[u8; META_BYTES]>,
}

impl V2Learners {
    fn new(request: &RequestV2, scale: [f64; 2], thumb: [f64; 2]) -> Self {
        Self {
            yaw: YawChoice::new(request.axes.yaw),
            mouse: Rls::new(Kind::Mouse),
            stick: Rls::new(Kind::Stick),
            gyro_fit: [Rls::new(Kind::Gyro), Rls::new(Kind::Gyro)],
            joint_sg: [JointStickGyro::new(), JointStickGyro::new()],
            lens: LensFast::default(),
            omega: [0.0; 2],
            scale,
            thumb,
            gyro_pad: request.gyro_pad().is_some(),
        }
    }

    fn from_snapshot(request: &RequestV2, snap: &LearnersSnapshot) -> Self {
        let mut learners = Self::new(request, snap.scale, snap.thumb);
        if let Some(fit) = snap.mouse_locked {
            learners.mouse = Rls::warm(Kind::Mouse, fit.gain, fit.lag_us, None);
        }
        if let Some(fit) = snap.stick_locked {
            learners.stick = Rls::warm(
                Kind::Stick,
                fit.gain,
                fit.lag_us,
                Some((fit.deadzone, fit.exponent)),
            );
        }
        if let Some(fit) = snap.gyro_locked
            && learners.gyro_pad
        {
            for gyro in &mut learners.gyro_fit {
                *gyro = Rls::warm(Kind::Gyro, fit.gain, fit.lag_us, None);
            }
        }
        if snap.yaw_decided {
            learners.yaw.prefer(snap.yaw_z);
        }
        learners.omega = snap.omega;
        learners
    }

    fn gyro_rls(&self) -> &Rls {
        &self.gyro_fit[usize::from(self.yaw.yaw_z())]
    }

    fn joint_rls(&self) -> &JointStickGyro {
        &self.joint_sg[usize::from(self.yaw.yaw_z())]
    }

    fn stick_locked_fit(&self) -> Option<RlsFit> {
        self.stick.locked_fit().or_else(|| {
            self.gyro_pad
                .then(|| self.joint_rls().stick_locked_fit())
                .flatten()
        })
    }

    fn gyro_locked_fit(&self) -> Option<RlsFit> {
        self.gyro_pad.then(|| {
            self.gyro_rls()
                .locked_fit()
                .or_else(|| self.joint_rls().gyro_locked_fit())
        })?
    }

    fn warm(&mut self, warm: &Warm) -> bool {
        let mut any = false;
        if let Some((gain, lag)) = warm.mouse
            && !self.mouse.locked()
        {
            self.mouse = Rls::warm(Kind::Mouse, gain, lag, None);
            any = true;
        }
        if let Some((gain, lag, curve)) = warm.stick
            && !self.stick.locked()
        {
            self.stick = Rls::warm(Kind::Stick, gain, lag, Some(curve));
            any = true;
        }
        if let Some((gain, lag)) = warm.gyro
            && self.gyro_pad
        {
            for fit in self.gyro_fit.iter_mut().filter(|f| !f.locked()) {
                *fit = Rls::warm(Kind::Gyro, gain, lag, None);
            }
            any = true;
        }
        if let Some(yaw_z) = warm.yaw_z {
            self.yaw.prefer(yaw_z);
        }
        any
    }

    fn any_warm(&self) -> bool {
        self.mouse.is_warm() || self.stick.is_warm() || self.gyro_pad && self.gyro_rls().is_warm()
    }

    fn warm_locked(&self) -> bool {
        self.mouse.warm_locked()
            || self.stick.warm_locked()
            || self.gyro_locked_fit().is_some() && self.gyro_rls().warm_locked()
    }

    fn best_fit(&self) -> f64 {
        [
            self.mouse.fit().map(|f| f.fit),
            self.stick.fit().map(|f| f.fit),
            self.gyro_pad
                .then(|| self.gyro_rls().fit())
                .flatten()
                .map(|f| f.fit),
            self.gyro_pad.then(|| self.joint_rls().best_fit()),
        ]
        .into_iter()
        .flatten()
        .fold(0.0, f64::max)
    }

    fn rescale(&mut self, scale: [f64; 2], thumb: [f64; 2]) {
        if scale == self.scale && thumb == self.thumb {
            return;
        }
        let ratio = [thumb[0] / self.thumb[0], thumb[1] / self.thumb[1]];
        let carry = |rls: &Rls| match rls.fit() {
            Some(fit) => Rls::warm(
                rls.kind(),
                [fit.gain[0] * ratio[0], fit.gain[1] * ratio[1]],
                fit.lag_us,
                Some((fit.deadzone, fit.exponent)),
            ),
            None => Rls::new(rls.kind()),
        };
        self.mouse = carry(&self.mouse);
        self.stick = carry(&self.stick);
        self.gyro_fit = [carry(&self.gyro_fit[0]), carry(&self.gyro_fit[1])];
        self.joint_sg = [JointStickGyro::new(), JointStickGyro::new()];
        self.lens.clear();
        self.omega = [0.0; 2];
        self.scale = scale;
        self.thumb = thumb;
    }

    #[allow(clippy::too_many_arguments)]
    fn feed(
        &mut self,
        c: Chunk,
        history: &InputHistory,
        gyro: &GyroHistory,
        sent: Option<(Model, u64, u64)>,
        focal: f64,
        cursor_paused: bool,
        stick_scratch: &mut StickIntegralScratch,
    ) -> Option<([f64; 2], [f64; 2], u64)> {
        let m = [c.dx, c.dy];
        let max_lag = super::calibrate::MAX_LAG_US
            .max(sent.map_or(0, |(_, ml, sl)| ml.max(sl)))
            .max(self.gyro_locked_fit().map_or(0, |f| f.lag_us));
        let earliest = c.t0_us.saturating_sub(max_lag);
        let gyro_on = self.gyro_pad && gyro.pad().is_some();

        // Precompute each lag's input queries once for the chunk so all curves/fits reuse them.
        // `InputHistory` and `GyroHistory` queries are O(log N) binary searches, so avoid cloning
        // either ring unless stick integrals actually need to be built.
        let mut mouse_deltas = [(0i64, 0i64); LAG_COUNT];
        let mut stick_active = [false; LAG_COUNT];
        let mut gyro_active = [false; LAG_COUNT];
        let mut gyro_angles = [[[0.0f64; 2]; LAG_COUNT]; 2];
        let mut any_stick_slot = false;
        let mut any_joint_slot = false;
        for (i, mouse_slot) in mouse_deltas.iter_mut().enumerate() {
            let lag = i as u64 * super::rls::LAG_STEP_US;
            let a = c.t0_us.saturating_sub(lag);
            let b = c.t1_us.saturating_sub(lag);
            *mouse_slot = history.mouse_between(a, b);
            stick_active[i] = history.stick_active(a, b);
            if gyro_on {
                let active = gyro.active(a, b);
                gyro_active[i] = active;
                if active {
                    gyro_angles[0][i] = gyro.angle(a, b, false);
                    gyro_angles[1][i] = gyro.angle(a, b, true);
                }
            }
            let mouse_still = *mouse_slot == (0, 0);
            if mouse_still && !(gyro_on && gyro_active[i]) {
                any_stick_slot = true;
            }
            if gyro_on && i % 2 == 0 && mouse_still {
                any_joint_slot = true;
            }
        }

        let mut stick_vals = [[[0.0f64; 2]; LAG_COUNT]; super::rls::STICK_CURVES.len()];
        let any_stick_deflected =
            (any_stick_slot || any_joint_slot) && history.has_stick_above(earliest, c.t1_us, 0.049);
        if any_stick_deflected {
            let mut lag_needed = [false; LAG_COUNT];
            for (i, slot) in lag_needed.iter_mut().enumerate() {
                *slot = mouse_deltas[i] == (0, 0)
                    && (!(gyro_on && gyro_active[i]) || (any_joint_slot && i % 2 == 0));
            }
            history.fill_stick_integrals_grid(
                earliest,
                c.t0_us,
                c.t1_us,
                super::rls::LAG_STEP_US,
                &super::rls::STICK_CURVES,
                &lag_needed,
                stick_scratch,
                &mut stick_vals,
            );
        }

        let lag_index = |lag: u64| (lag / super::rls::LAG_STEP_US) as usize;
        // Each kind learns only from chunks the others did not turn. While an unpinned OS cursor
        // is pausing an already-locked channel (e.g. pause/inventory menu), freeze its RLS updates
        // so cursor moves over menus do not destroy the learned gain; unlocked channels still
        // learn so games with a permanently visible cursor can lock and pin.
        if !(cursor_paused && self.mouse.locked()) {
            self.mouse.update(m, |_, lag| {
                let i = lag_index(lag);
                if stick_active[i] || gyro_on && gyro_active[i] {
                    return None;
                }
                let (x, y) = mouse_deltas[i];
                Some([x as f64, y as f64])
            });
        }
        if !(cursor_paused && self.stick.locked()) {
            self.stick.update(m, |(deadzone, exponent), lag| {
                let i = lag_index(lag);
                if mouse_deltas[i] != (0, 0) || gyro_on && gyro_active[i] {
                    return None;
                }
                Some(if let Some(c_idx) = stick_curve_index(deadzone, exponent) {
                    stick_vals[c_idx][i]
                } else if any_stick_deflected {
                    let a = c.t0_us.saturating_sub(lag);
                    let b = c.t1_us.saturating_sub(lag);
                    history.stick_integral(a, b, deadzone, exponent)
                } else {
                    [0.0; 2]
                })
            });
        }
        if gyro_on {
            for (yaw_z_idx, (fit, joint)) in self
                .gyro_fit
                .iter_mut()
                .zip(self.joint_sg.iter_mut())
                .enumerate()
            {
                if !(cursor_paused && fit.locked()) {
                    fit.update(m, |_, lag| {
                        let i = lag_index(lag);
                        if mouse_deltas[i] != (0, 0) || stick_active[i] {
                            return None;
                        }
                        Some(if gyro_active[i] {
                            gyro_angles[yaw_z_idx][i]
                        } else {
                            [0.0; 2]
                        })
                    });
                }
                let joint_locked =
                    joint.stick_locked_fit().is_some() || joint.gyro_locked_fit().is_some();
                if !(cursor_paused && joint_locked) {
                    joint.update(m, |(deadzone, exponent), lag| {
                        let i = lag_index(lag);
                        if mouse_deltas[i] != (0, 0) {
                            return None;
                        }
                        let u_s = if let Some(c_idx) = stick_curve_index(deadzone, exponent) {
                            stick_vals[c_idx][i]
                        } else if any_stick_deflected {
                            let a = c.t0_us.saturating_sub(lag);
                            let b = c.t1_us.saturating_sub(lag);
                            history.stick_integral(a, b, deadzone, exponent)
                        } else {
                            [0.0; 2]
                        };
                        let any_g = gyro_active[i];
                        let u_g = if any_g {
                            gyro_angles[yaw_z_idx][i]
                        } else {
                            [0.0; 2]
                        };
                        Some((u_s, u_g))
                    });
                }
            }
            let fits = [0usize, 1].map(|i| {
                let solo = self.gyro_fit[i].fit().map(|f| f.fit);
                let joint = (self.joint_sg[i].gyro_locked_fit().is_some())
                    .then(|| self.joint_sg[i].best_fit());
                match (solo, joint) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                }
            });
            self.yaw.observe(fits);
        }
        // The camera's rate: the content moves against it.
        let seconds = (c.t1_us - c.t0_us) as f64 / 1e6;
        if focal > 0.0 && seconds > 0.0 {
            for (axis, value) in self.omega.iter_mut().enumerate() {
                let rate = -m[axis] * self.scale[axis] / focal / seconds;
                *value += (rate - *value) * OMEGA_RATE;
            }
        }
        self.predict(c, history, gyro, sent)
            .map(|predicted| (m, predicted, c.t1_us))
    }

    fn predict(
        &self,
        c: Chunk,
        history: &InputHistory,
        gyro: &GyroHistory,
        sent: Option<(Model, u64, u64)>,
    ) -> Option<[f64; 2]> {
        let span = |lag: u64| (c.t0_us.saturating_sub(lag), c.t1_us.saturating_sub(lag));
        let thumb = |g: [f32; 2]| {
            [
                f64::from(g[0]) / self.scale[0],
                f64::from(g[1]) / self.scale[1],
            ]
        };
        let mut predicted = [0.0f64; 2];
        let mut any = false;
        if let Some((model, mouse_lag, stick_lag)) = sent {
            if model.mouse_locked {
                let (a, b) = span(mouse_lag);
                let (x, y) = history.mouse_between(a, b);
                let g = thumb(model.mouse_gain);
                predicted[0] += g[0] * x as f64;
                predicted[1] += g[1] * y as f64;
                any = true;
            }
            if model.stick_locked {
                let (a, b) = span(stick_lag);
                let u = history.stick_integral(a, b, model.stick_deadzone, model.stick_exponent);
                let g = thumb(model.stick_gain);
                predicted[0] += g[0] * u[0];
                predicted[1] += g[1] * u[1];
                any = true;
            }
        }
        if let Some(fit) = self.gyro_locked_fit() {
            let (a, b) = span(fit.lag_us);
            let u = gyro.angle(a, b, self.yaw.yaw_z());
            predicted[0] += fit.gain[0] * u[0];
            predicted[1] += fit.gain[1] * u[1];
            any = true;
        }
        any.then_some(predicted)
    }
}

impl V2State {
    fn new(request: RequestV2, generation: u16, scale: [f64; 2], thumb: [f64; 2]) -> Self {
        let learners = V2Learners::new(&request, scale, thumb);
        let snapshot = LearnersSnapshot::from_learners(&learners);
        Self {
            request,
            gyro: GyroHistory::new(request.gyro_pad(), request.axes),
            learners: Some(learners),
            snapshot,
            pending_omega_zero: false,
            stick_scratch: StickIntegralScratch::default(),
            reusable_checks: Vec::new(),
            confidence: Confidence::new(false),
            hud: HudStability::default(),
            chunk: None,
            pending_chunks: Vec::new(),
            pending_at_us: None,
            generation,
            sent: None,
            force: true,
            metas: VecDeque::new(),
        }
    }

    fn ensure_learners(&mut self) -> &mut V2Learners {
        let request = &self.request;
        let snapshot = &self.snapshot;
        self.learners
            .get_or_insert_with(|| V2Learners::from_snapshot(request, snapshot))
    }

    pub fn request(&self) -> &RequestV2 {
        &self.request
    }

    pub fn confidence(&self) -> &Confidence {
        &self.confidence
    }

    pub(super) fn scale(&self) -> [f64; 2] {
        self.snapshot.scale
    }

    pub(super) fn yaw_z_decided(&self) -> Option<bool> {
        self.snapshot.yaw_decided.then_some(self.snapshot.yaw_z)
    }

    /// The fast fit of mouse, stick and the gyro (with the yaw axis in force), while locked.
    pub fn locked_fits(&self) -> [Option<RlsFit>; 3] {
        [
            self.snapshot.mouse_locked,
            self.stick_locked_fit(),
            self.gyro_locked_fit(),
        ]
    }

    fn stick_locked_fit(&self) -> Option<RlsFit> {
        self.snapshot.stick_locked
    }

    fn gyro_locked_fit(&self) -> Option<RlsFit> {
        self.gyro.pad().and(self.snapshot.gyro_locked)
    }

    /// Starts the fits that have not locked from a saved prior (thumbnail pixels per unit).
    fn warm(&mut self, warm: &Warm) {
        let any = {
            let learners = self.ensure_learners();
            let any = learners.warm(warm);
            self.snapshot = LearnersSnapshot::from_learners(learners);
            any
        };
        if any && !self.any_locked() {
            self.confidence = Confidence::new(true);
        }
    }

    pub(super) fn any_locked(&self) -> bool {
        self.snapshot.any_locked()
    }

    fn any_warm(&self) -> bool {
        self.snapshot.any_warm
    }

    fn warm_locked(&self) -> bool {
        self.snapshot.warm_locked
    }

    /// The best explained share of any fast fit, for the confidence while none is locked.
    fn best_fit(&self) -> f64 {
        self.snapshot.best_fit
    }

    /// A new thumbnail scale: what was learned carries over at constant angular/fractional-screen
    /// sensitivity (scaled by `new_thumb / old_thumb`), warm.
    fn rescale(&mut self, scale: [f64; 2], thumb: [f64; 2]) {
        let learners = self.ensure_learners();
        learners.rescale(scale, thumb);
        self.snapshot = LearnersSnapshot::from_learners(learners);
        self.pending_omega_zero = false;
        self.chunk = None;
        self.pending_chunks.clear();
        self.pending_at_us = None;
    }

    fn accumulate_chunk(&mut self, span: (u64, u64), turn: Turn) -> Option<Chunk> {
        let (t0_us, t1_us) = span;
        if turn.confidence < MIN_CONFIDENCE {
            self.chunk = None;
            return None;
        }
        let (dx, dy) = (f64::from(turn.dx), f64::from(turn.dy));
        let chunk = match self.chunk {
            Some(mut open) if open.t1_us == t0_us => {
                open.t1_us = t1_us;
                open.dx += dx;
                open.dy += dy;
                open
            }
            _ => Chunk {
                t0_us,
                t1_us,
                dx,
                dy,
            },
        };
        if chunk.t1_us - chunk.t0_us < CHUNK_US {
            self.chunk = Some(chunk);
            return None;
        }
        self.chunk = None;
        Some(chunk)
    }

    /// A measured move under the lens in force: summed into chunks, each of which teaches the
    /// fits, checks the model the client has and moves the confidence.
    fn on_turn(
        &mut self,
        span: (u64, u64),
        turn: Turn,
        history: &InputHistory,
        focal: f64,
        cursor_paused: bool,
    ) {
        if let Some(chunk) = self.accumulate_chunk(span, turn) {
            let request = &self.request;
            let snapshot = &self.snapshot;
            let learners = self
                .learners
                .get_or_insert_with(|| V2Learners::from_snapshot(request, snapshot));
            let check = learners.feed(
                chunk,
                history,
                &self.gyro,
                self.sent,
                focal,
                cursor_paused,
                &mut self.stick_scratch,
            );
            self.snapshot = LearnersSnapshot::from_learners(learners);
            if let Some((m, predicted, at_us)) = check {
                self.confidence.on_check(m, predicted, at_us);
            }
        }
    }

    fn stage_turn(
        &mut self,
        span: (u64, u64),
        turn: Turn,
        focal: f64,
        at_us: u64,
        cursor_paused: bool,
    ) {
        self.pending_at_us = Some(self.pending_at_us.map_or(at_us, |prev| prev.max(at_us)));
        if let Some(chunk) = self.accumulate_chunk(span, turn) {
            self.pending_chunks.push(PendingChunk {
                chunk,
                focal,
                cursor_paused,
            });
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending_chunks.is_empty()
    }

    pub(super) fn take_fit_input(&mut self, need_learners: bool) -> Option<V2FitInput> {
        if !need_learners && self.pending_chunks.is_empty() {
            return None;
        }
        let chunks = std::mem::take(&mut self.pending_chunks);
        let max_at_us = self.pending_at_us.take();
        let gyro = self
            .earliest_input_us_for(&chunks)
            .map_or_else(|| self.gyro.since(u64::MAX), |t| self.gyro.since(t));
        // Move `V2Learners` out instead of cloning ~200 KiB every chunk; `self.snapshot` serves
        // all read queries while the job runs off-lock, and `publish` returns ownership.
        let learners = self
            .learners
            .take()
            .unwrap_or_else(|| V2Learners::from_snapshot(&self.request, &self.snapshot));
        Some(V2FitInput {
            learners,
            gyro,
            sent: self.sent,
            chunks,
            max_at_us,
            stick_scratch: std::mem::take(&mut self.stick_scratch),
            checks: std::mem::take(&mut self.reusable_checks),
        })
    }

    fn earliest_input_us_for(&self, chunks: &[PendingChunk]) -> Option<u64> {
        let earliest_chunk = chunks.iter().map(|pending| pending.chunk.t0_us).min()?;
        let max_lag = super::calibrate::MAX_LAG_US
            .max(self.sent.map_or(0, |(_, ml, sl)| ml.max(sl)))
            .max(self.gyro_locked_fit().map_or(0, |f| f.lag_us));
        Some(earliest_chunk.saturating_sub(max_lag))
    }

    pub(super) fn publish(&mut self, mut out: V2FitOutput, calibrator_locked: bool) {
        if self.pending_omega_zero {
            out.learners.omega = [0.0; 2];
            self.pending_omega_zero = false;
        }
        self.snapshot = LearnersSnapshot::from_learners(&out.learners);
        self.learners = Some(out.learners);
        self.stick_scratch = out.stick_scratch;
        if self.pending_chunks.is_empty() {
            self.pending_chunks = out.chunks;
        }
        for &(m, predicted, at_us) in &out.checks {
            self.confidence.on_check(m, predicted, at_us);
        }
        out.checks.clear();
        self.reusable_checks = out.checks;
        if let Some(at_us) = out.max_at_us {
            let (locked, warm, fit) = (
                calibrator_locked || self.any_locked(),
                self.any_warm(),
                self.best_fit(),
            );
            self.confidence.update(locked, warm, fit, at_us);
        }
    }

    /// The model the client is sent: the calibrator's `base`, with each kind the calibrator
    /// has not locked taken from its fast fit once that locked, under the request's limit of
    /// the shift. With the lags of mouse and pad its tags count by (the calibrator's are
    /// `lags`).
    fn compose(&self, base: Model, lags: (u64, u64)) -> (Model, u64, u64) {
        let mut model = base;
        let (mut mouse_lag, mut stick_lag) = lags;
        let picture = |g: [f64; 2]| {
            let clamp = |v: f64| {
                if v.is_finite() {
                    v.clamp(-f64::from(MAX_GAIN), f64::from(MAX_GAIN)) as f32
                } else {
                    0.0
                }
            };
            [
                clamp(g[0] * self.snapshot.scale[0]),
                clamp(g[1] * self.snapshot.scale[1]),
            ]
        };
        let mut fits = Vec::new();
        if !model.mouse_locked
            && let Some(fit) = self.snapshot.mouse_locked
        {
            model.mouse_locked = true;
            model.mouse_gain = picture(fit.gain);
            mouse_lag = fit.lag_us;
            fits.push(fit.fit);
        }
        if !model.stick_locked
            && let Some(fit) = self.stick_locked_fit()
        {
            model.stick_locked = true;
            model.stick_gain = picture(fit.gain);
            model.stick_deadzone = fit.deadzone;
            model.stick_exponent = fit.exponent;
            stick_lag = fit.lag_us;
            fits.push(fit.fit);
        }
        if !fits.is_empty() {
            model.lag_us = if model.mouse_locked || !model.stick_locked {
                mouse_lag
            } else {
                stick_lag
            } as u32;
            model.confidence = fits
                .into_iter()
                .fold(f64::from(model.confidence), f64::max)
                .clamp(0.0, 1.0) as f32;
        }
        model.max_offset = self.max_offset(&model);
        (model, mouse_lag, stick_lag)
    }

    /// The model's limit of the shift with the request's share of the picture
    /// (`RequestV2::max_offset`) in place of the host's 15%, keeping a lens's tighter limit.
    fn max_offset(&self, model: &Model) -> [f32; 2] {
        let share = self.request.max_offset();
        let edges = [model.picture_width, model.picture_height];
        core::array::from_fn(|axis| {
            let edge = f32::from(edges[axis]);
            let flat = edge * MAX_OFFSET;
            let wanted = edge * share;
            if model.max_offset[axis] < flat - 0.01 {
                model.max_offset[axis].min(wanted)
            } else {
                wanted
            }
        })
    }

    /// The lags of mouse and pad the tags count by: the last model sent's.
    fn lags(&self) -> Option<(u64, u64)> {
        self.sent.map(|(_, mouse, stick)| (mouse, stick))
    }

    /// The meta of `frame`, captured at `capture_us`.
    fn meta(&self, frame: u32, capture_us: u64) -> FrameWarpV2Meta {
        let gyro_fit = self.gyro_locked_fit();
        let gyro_lag = gyro_fit
            .map(|f| f.lag_us)
            .or_else(|| self.snapshot.gyro_fit.map(|f| f.lag_us))
            .or_else(|| self.lags().map(|(mouse, _)| mouse))
            .unwrap_or(super::calibrate::DEFAULT_LAG_US);
        let reflected = capture_us.saturating_sub(gyro_lag);
        let (gyro_seq, gyro_held_us) = self.gyro.tag(reflected);
        let gyro_tag = self.gyro.reading_at(reflected).filter(|_| gyro_seq != 0);
        let gain = self
            .gyro
            .pad()
            .and_then(|_| self.gyro_locked_fit().or(self.snapshot.gyro_fit))
            .map_or([0.0; 2], |f| {
                let picture = |g: f64, scale: f64| {
                    let v = g * scale;
                    if v.is_finite() {
                        v.clamp(-f64::from(MAX_GAIN), f64::from(MAX_GAIN)) as f32
                    } else {
                        0.0
                    }
                };
                [
                    picture(f.gain[0], self.snapshot.scale[0]),
                    picture(f.gain[1], self.snapshot.scale[1]),
                ]
            });
        let mut flags = self.confidence.flags(capture_us);
        if gyro_fit.is_some() {
            flags |= meta_flags::GYRO_LOCKED;
        }
        if self.gyro.pad().is_some() && self.snapshot.yaw_z {
            flags |= meta_flags::GYRO_YAW_Z;
        }
        if self.warm_locked() {
            flags |= meta_flags::PRIOR_WARM_LOCKED;
        }
        if gyro_tag.is_some() {
            flags |= meta_flags::GYRO_TAGGED;
        }
        if self.hud.known() && self.hud.value() < HUD_STEADY {
            flags |= meta_flags::HUD_SOFT_EDGE;
        }
        let milli = |rate: f64| (rate * 1000.0).round().clamp(-1e9, 1e9) as i32;
        FrameWarpV2Meta {
            flags,
            model_generation: self.generation,
            frame,
            camera_confidence: to_unit16(self.confidence.value()),
            hud_stability: to_unit16(self.hud.value()),
            gyro_seq,
            gyro_held_us,
            gyro_gain: gain,
            omega_mrad_s: [milli(self.snapshot.omega[0]), milli(self.snapshot.omega[1])],
            edge_fade_strength: DEFAULT_EDGE_FADE,
            hud_guard: DEFAULT_HUD_GUARD,
            gyro_tag: gyro_tag.unwrap_or(0),
        }
    }
}

/// The hooks the host calls; each does nothing without a [`V2State`].
impl FrameWarpHost {
    /// Picture pixels per thumbnail pixel.
    fn v2_scale(&self) -> [f64; 2] {
        [
            f64::from(self.content.2.max(1)) / self.thumbnail.0.max(1) as f64,
            f64::from(self.content.3.max(1)) / self.thumbnail.1.max(1) as f64,
        ]
    }

    /// Thumbnail size in thumbnail pixels.
    fn v2_thumb(&self) -> [f64; 2] {
        [
            self.thumbnail.0.max(1) as f64,
            self.thumbnail.1.max(1) as f64,
        ]
    }

    /// After a request: one that turns Frame Warp on keeps (the same request again, not
    /// starting) or makes the [`V2State`], and the model goes out again; a stop drops it.
    pub(super) fn v2_request(&mut self, request: RequestV2, starting: bool) {
        if !request.base.enabled {
            self.v2 = None;
            return;
        }
        if starting || self.v2.as_ref().is_none_or(|v2| v2.request != request) {
            // The generations go on counting, so a new state's first model is a new one.
            let generation = self.v2.as_ref().map_or(0, |v2| v2.generation);
            let mut v2 = Box::new(V2State::new(
                request,
                generation,
                self.v2_scale(),
                self.v2_thumb(),
            ));
            v2.warm(&self.v2_warm());
            self.v2 = Some(v2);
        }
        if let Some(v2) = self.v2.as_mut() {
            v2.force = true;
        }
    }

    /// A motion packet the control thread decoded at `at_us`: the gyro pad's gyro readings
    /// count for a client that turns by the gyro.
    pub fn on_motion(&mut self, number: u8, kind: u8, xyz: [f32; 3], at_us: u64) {
        if let Some(v2) = self.v2.as_mut().filter(|_| self.enabled) {
            v2.gyro.on_motion(number, kind, xyz, at_us);
        }
    }

    /// Whether the host's pointer shows: a menu or a pause, not the camera.
    pub fn on_cursor(&mut self, visible: bool) {
        if let Some(v2) = self.v2.as_mut() {
            v2.confidence.on_cursor(visible);
        }
    }

    /// The host's pointer position (`Some([x, y])` when visible, `None` when hidden) at `at_us`.
    pub fn on_cursor_pos(&mut self, pos: Option<[i32; 2]>, at_us: u64) {
        if let Some(v2) = self.v2.as_mut() {
            v2.confidence.on_cursor_pos(pos, at_us);
        }
    }

    /// The next meta to send (unreliable).
    pub fn take_meta(&mut self) -> Option<[u8; META_BYTES]> {
        self.v2.as_mut()?.metas.pop_front()
    }

    /// The [`V2State`], while Frame Warp is on.
    pub fn v2(&self) -> Option<&V2State> {
        self.v2.as_deref()
    }

    /// The thumbnail or picture size changed.
    pub(super) fn v2_resized(&mut self) {
        let scale = self.v2_scale();
        let thumb = self.v2_thumb();
        if let Some(v2) = self.v2.as_mut() {
            v2.rescale(scale, thumb);
        }
    }

    /// A measured thumbnail's scene: a cut drops the confidence, clears stale chunks and angular
    /// velocity, and returns `true` so callers skip teaching from the cross-scene transition.
    pub(super) fn v2_scene(
        &mut self,
        scene: Option<Scene>,
        motion: Option<&Motion>,
        at_us: u64,
    ) -> bool {
        let locked = self.calibrator.locked();
        let Some(v2) = self.v2.as_mut() else {
            return false;
        };
        if scene.is_some_and(|s| s.cut(motion.map(|m| m.confidence))) {
            v2.confidence.on_cut(at_us);
            v2.chunk = None;
            v2.pending_chunks.clear();
            v2.pending_at_us = None;
            v2.snapshot.omega = [0.0; 2];
            if let Some(learners) = v2.learners.as_mut() {
                learners.omega = [0.0; 2];
            } else {
                v2.pending_omega_zero = true;
            }
            let (locked, warm, fit) = (locked || v2.any_locked(), v2.any_warm(), v2.best_fit());
            v2.confidence.update(locked, warm, fit, at_us);
            return true;
        }
        false
    }

    /// Whether the gyro turned the camera in the input that captures from `t0_us` to `t1_us`
    /// show (the lens learns from gyro turns too).
    pub(super) fn v2_turning(&self, t0_us: u64, t1_us: u64) -> bool {
        self.v2.as_deref().is_some_and(|v2| {
            let lag = self.calibrator.mouse_lag_us() + super::LENS_INPUT_MARGIN_US;
            v2.gyro.pad().is_some()
                && v2.gyro.active(
                    t0_us.saturating_sub(lag),
                    t1_us.saturating_sub(lag) + 2 * super::LENS_INPUT_MARGIN_US,
                )
        })
    }

    /// A move the player's turning made: the fast lens learns from it, and until the field of
    /// view the calibrator's own lens learns is decided, the fast one is in force.
    pub(super) fn v2_lens(&mut self, motion: &Motion) {
        let layout = *self.calibrator.layout();
        let Some(v2) = self.v2.as_mut() else { return };
        let learners = v2.ensure_learners();
        if learners.lens.observe(&layout, motion) {
            self.lens.set_prior(learners.lens.tangent());
            self.apply_lens();
            self.fit_epoch += 1;
        }
    }

    /// A confident measured move from `t0_us` to `t1_us`, as the turn at the picture's centre.
    pub(super) fn v2_turn(
        &mut self,
        span: (u64, u64),
        turn: Turn,
        now_us: u64,
        cursor_paused: bool,
    ) {
        let focal = self
            .calibrator
            .lens()
            .map(|lens| self.calibrator.layout().focal(lens))
            // No lens learned: a 90 degree field of view, for the rate only.
            .unwrap_or(f64::from(self.content.2.max(1)) * 0.5);
        let locked = self.calibrator.locked();
        let Some(v2) = self.v2.as_mut() else { return };
        v2.on_turn(span, turn, &self.history, focal, cursor_paused);
        let (locked, warm, fit) = (locked || v2.any_locked(), v2.any_warm(), v2.best_fit());
        v2.confidence.update(locked, warm, fit, now_us.max(span.1));
    }

    /// Stages a measured turn for off-lock learning in [`super::FitJob`].
    pub(super) fn v2_stage_turn(
        &mut self,
        span: (u64, u64),
        turn: Turn,
        now_us: u64,
        cursor_paused: bool,
    ) {
        let focal = self
            .calibrator
            .lens()
            .map(|lens| self.calibrator.layout().focal(lens))
            // No lens learned: a 90 degree field of view, for the rate only.
            .unwrap_or(f64::from(self.content.2.max(1)) * 0.5);
        let locked = self.calibrator.locked();
        let Some(v2) = self.v2.as_mut() else { return };
        let at_us = now_us.max(span.1);
        v2.stage_turn(span, turn, focal, at_us, cursor_paused);
        if !v2.has_pending() {
            let (locked, warm, fit) = (locked || v2.any_locked(), v2.any_warm(), v2.best_fit());
            v2.confidence.update(locked, warm, fit, at_us);
            v2.pending_at_us = None;
        }
    }

    /// A HUD mask the client is sent, as laid over the picture.
    pub(super) fn v2_hud(&mut self, placed: &Mask) {
        if let Some(v2) = self.v2.as_mut() {
            v2.hud.observe(placed);
        }
    }

    /// The lags of mouse and pad the tags count by, once a model was sent.
    pub(super) fn v2_lags(&self) -> Option<(u64, u64)> {
        self.v2.as_deref()?.lags()
    }

    /// The model generation the tags carry: that of the model the client was sent last.
    pub(super) fn wire_generation(&self) -> u16 {
        self.v2.as_deref().map_or(0, |v2| v2.generation)
    }

    /// The model the client was sent last, for the statistics.
    pub(super) fn v2_model(&self) -> Option<Model> {
        self.v2.as_deref()?.sent.map(|(model, ..)| model)
    }

    /// Queues frame `frame`'s meta, captured at `capture_us`.
    pub(super) fn v2_tag(&mut self, frame: u32, capture_us: u64) {
        let locked = self.calibrator.locked();
        let Some(v2) = self.v2.as_mut() else { return };
        let (locked, warm, fit) = (locked || v2.any_locked(), v2.any_warm(), v2.best_fit());
        v2.confidence.update(locked, warm, fit, capture_us);
        if let Some(wire) = v2.meta(frame, capture_us).encode() {
            if v2.metas.len() == PENDING_METAS {
                v2.metas.pop_front();
            }
            v2.metas.push_back(wire);
        }
    }

    /// The model to send, when it changed: the composed model ([`V2State`]); a change of the
    /// calibrator's shows in it when it matters.
    pub(super) fn v2_take_model(&mut self) -> Option<[u8; MODEL_BYTES]> {
        let base = self.calibrator.model(0);
        let lags = (
            self.calibrator.mouse_lag_us(),
            self.calibrator.stick_lag_us(),
        );
        let v2 = self.v2.as_mut()?;
        let (mut model, mouse_lag, stick_lag) = v2.compose(base, lags);
        let changed = v2.force || v2.sent.is_none_or(|(sent, ..)| changed(&sent, &model));
        if !changed {
            return None;
        }
        v2.force = false;
        v2.generation = v2.generation.wrapping_add(1);
        model.generation = v2.generation;
        v2.sent = Some((model, mouse_lag, stick_lag));
        model.encode()
    }
}

/// Whether `model` differs enough from `sent` to send it.
fn changed(sent: &Model, model: &Model) -> bool {
    let moved = |a: [f32; 2], b: [f32; 2], by: f32| {
        (0..2).any(|i| {
            let scale = a[i].abs().max(b[i].abs()).max(1e-6);
            (a[i] - b[i]).abs() / scale > by
        })
    };
    sent.mouse_locked != model.mouse_locked
        || sent.stick_locked != model.stick_locked
        || (sent.picture_width, sent.picture_height) != (model.picture_width, model.picture_height)
        || model.mouse_locked && moved(sent.mouse_gain, model.mouse_gain, GAIN_CHANGE)
        || model.stick_locked && moved(sent.stick_gain, model.stick_gain, GAIN_CHANGE)
        || model.stick_locked
            && (sent.stick_deadzone != model.stick_deadzone
                || sent.stick_exponent != model.stick_exponent)
        || model.locked() && sent.lag_us.abs_diff(model.lag_us) > LAG_CHANGE_US
        || model.locked()
            && (sent.focal - model.focal).abs() > FOCAL_CHANGE * sent.focal.max(model.focal)
        || moved(sent.max_offset, model.max_offset, GAIN_CHANGE)
}

#[cfg(test)]
mod tests;
