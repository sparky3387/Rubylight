//! Frame Warp 2 through the host: what a client is sent while the fast fits learn the synthetic
//! 60 fps game of [`crate::frame_warp::rls::tests`]. No fit job runs, so the calibrator never
//! locks and whatever locks is the fast fits' work.

use rubylight_protocol::frame_warp::{FrameWarpRequest, Tags};
use rubylight_protocol::frame_warp_v2::{GyroAxes, YawSource};

use super::*;
use crate::frame_warp::Measured;
use crate::frame_warp::calibrate::Prior;
use crate::frame_warp::gyro::GYRO_KIND;
use crate::frame_warp::rls::tests::{
    FIRST_CAPTURE_US, FRAME_US, gyro_turns, mouse_moves, mouse_turns, rendered, stick_flicks,
    stick_states,
};

const PICTURE: (u16, u16) = (1920, 1080);
/// Picture pixels per thumbnail pixel at that size (256 x 144 thumbnails).
const SCALE: f64 = 7.5;
/// An older Nightjar's request (version 1, eight bytes): on, no pad, the lens, no mask.
const VERSION_1: [u8; 8] = [1, 1, 0xFF, 1, 0, 0, 0, 0];

#[derive(Clone, Copy, Debug)]
enum Input {
    Mouse(i16, i16),
    Stick((i16, i16)),
    Gyro([f32; 3]),
}

fn request(gyro: Option<YawSource>, max_offset_milli: u16) -> RequestV2 {
    RequestV2 {
        gyro: gyro.is_some(),
        axes: GyroAxes {
            yaw: gyro.unwrap_or_default(),
            ..GyroAxes::default()
        },
        max_offset_milli,
        ..RequestV2::new(FrameWarpRequest {
            enabled: true,
            controller: Some(0),
            mask_max_width: 0,
            lens: true,
        })
    }
}

fn mouse_inputs(end: u64) -> Vec<(u64, Input)> {
    mouse_moves(end)
        .into_iter()
        .map(|(t, dx, dy)| (t, Input::Mouse(dx, dy)))
        .collect()
}

fn gyro_inputs(end: u64, upright: bool) -> Vec<(u64, Input)> {
    let mut out = Vec::new();
    gyro_turns(end, upright, &mut |_, _, xyz, t| {
        out.push((t, Input::Gyro(xyz)))
    });
    out
}

/// The content's offset of a game turned by the gyro readings of [`gyro_inputs`].
fn gyro_offset(end: u64, upright: bool, gain: f64, lag: u64) -> impl Fn(u64) -> [f64; 2] {
    let axes = GyroAxes {
        yaw: YawSource::Auto,
        ..GyroAxes::default()
    };
    let mut gyro = GyroHistory::new(Some(0), axes);
    gyro_turns(end, upright, &mut |n, k, xyz, t| {
        gyro.on_motion(n, k, xyz, t);
    });
    move |t| {
        let turned = gyro.angle(0, t.saturating_sub(lag), upright);
        [gain * turned[0], gain * turned[1]]
    }
}

/// The synthetic game streamed through the host, captured every frame and each capture's
/// shift measured against the one before.
struct Stream {
    host: FrameWarpHost,
    /// The player's input, by time.
    inputs: Vec<(u64, Input)>,
    next: usize,
    /// The last capture's time and content offset.
    last: Option<(u64, [f64; 2])>,
    frame: u32,
    models: Vec<(u64, Model)>,
    metas: Vec<(u64, FrameWarpV2Meta)>,
    tags: Option<Tags>,
}

impl Stream {
    fn new(request: RequestV2, inputs: Vec<(u64, Input)>) -> Self {
        let mut host = FrameWarpHost::new(PICTURE);
        assert_eq!(host.on_request(&request.encode()), Some(true));
        assert_eq!(host.thumbnail, (256, 144));
        Self {
            host,
            inputs,
            next: 0,
            last: None,
            frame: 0,
            models: Vec::new(),
            metas: Vec::new(),
            tags: None,
        }
    }

    /// Captures until `end` of a game whose content offset at its frame `t` is `offset(t)`;
    /// `scene(t)` is how the capture at `t` compares with the one before.
    fn run(
        &mut self,
        end: u64,
        offset: &impl Fn(u64) -> [f64; 2],
        scene: impl Fn(u64) -> Option<Scene>,
    ) {
        let mut t = self.next_capture();
        while t < end {
            self.capture(t, offset(rendered(t)), scene(t));
            t += FRAME_US;
        }
    }

    fn next_capture(&self) -> u64 {
        self.last.map_or(FIRST_CAPTURE_US, |(t, _)| t + FRAME_US)
    }

    /// One capture at `t`: the input before it, the measured shift, the model the control loop
    /// takes, the frame's tags and its meta.
    fn capture(&mut self, t: u64, offset: [f64; 2], scene: Option<Scene>) {
        while let Some(&(at, input)) = self.inputs.get(self.next).filter(|(at, _)| *at <= t) {
            match input {
                Input::Mouse(dx, dy) => self.host.on_mouse(dx, dy, at),
                Input::Stick(stick) => self.host.on_controller(0, stick, at),
                Input::Gyro(xyz) => self.host.on_motion(0, GYRO_KIND, xyz, at),
            }
            self.next += 1;
        }
        if let Some((t0, before)) = self.last {
            let moved = [offset[0] - before[0], offset[1] - before[1]];
            let measured = Measured {
                size: self.host.thumbnail,
                at_us: t,
                shift: Some((t0, Motion::uniform(moved[0] as f32, moved[1] as f32, 0.9))),
                resets: self.host.resets.thumbnail,
                scene,
            };
            assert!(self.host.on_measured(&measured, t));
        }
        self.last = Some((t, offset));
        if let Some(wire) = self.host.take_model() {
            self.models
                .push((t, Model::decode(&wire).expect("a valid model")));
        }
        self.frame += 1;
        self.host.tag(self.frame, t);
        while let Some(wire) = self.host.take_tags() {
            self.tags = Some(Tags::decode(&wire).expect("valid tags"));
        }
        while let Some(wire) = self.host.take_meta() {
            let meta = FrameWarpV2Meta::decode(&wire).expect("a valid meta");
            assert_eq!(meta.frame, self.frame);
            self.metas.push((t, meta));
        }
    }

    fn model(&self) -> Model {
        self.models.last().expect("a model").1
    }

    fn meta(&self) -> FrameWarpV2Meta {
        self.metas.last().expect("a meta").1
    }

    /// The first model that `locked` says is locked, and when it came.
    fn locked(&self, locked: impl Fn(&Model) -> bool) -> Option<(u64, Model)> {
        self.models.iter().copied().find(|(_, m)| locked(m))
    }

    /// When the first meta from `from` on that `wanted` takes came.
    fn meta_from(&self, from: u64, wanted: impl Fn(&FrameWarpV2Meta) -> bool) -> Option<u64> {
        self.metas
            .iter()
            .find(|(t, m)| *t >= from && wanted(m))
            .map(|(t, _)| *t)
    }
}

fn mouse_stream(end: u64, gain: f64, lag: u64) -> (Stream, impl Fn(u64) -> [f64; 2]) {
    let history = mouse_turns(end);
    let offset = move |t: u64| {
        let (x, y) = history.mouse_at(t.saturating_sub(lag));
        [gain * x as f64, gain * y as f64]
    };
    (Stream::new(request(None, 0), mouse_inputs(end)), offset)
}

fn near(value: f32, truth: f64, share: f64) -> bool {
    (f64::from(value) / truth - 1.0).abs() < share
}

#[test]
fn an_older_clients_request_is_ignored() {
    let mut host = FrameWarpHost::new(PICTURE);
    assert_eq!(host.on_request(&VERSION_1), None);
    // Nor padded to twelve bytes: its version byte says 1.
    let mut padded = [0u8; 12];
    padded[..8].copy_from_slice(&VERSION_1);
    assert_eq!(host.on_request(&padded), None);
    assert!(!host.enabled() && host.v2().is_none());
    host.on_mouse(5, 0, 1_000);
    host.on_motion(0, GYRO_KIND, [0.0, 90.0, 0.0], 2_000);
    host.tag(1, 20_000);
    assert_eq!(host.take_model(), None);
    assert_eq!(host.take_tags(), None);
    assert_eq!(host.take_meta(), None);
    assert_eq!(host.take_mask(), None);
    // One in the middle of a version 2 client's session changes nothing.
    let mut stream = Stream::new(request(None, 0), Vec::new());
    stream.run(100_000, &|_| [0.0; 2], |_| None);
    assert_eq!(stream.host.on_request(&VERSION_1), None);
    assert!(stream.host.enabled());
    let (models, metas) = (stream.models.len(), stream.metas.len());
    stream.run(200_000, &|_| [0.0; 2], |_| None);
    assert_eq!(stream.models.len(), models);
    assert!(stream.metas.len() > metas);
}

#[test]
fn a_cold_mouse_lock_reaches_the_client_within_a_second() {
    let (gain, lag) = (-0.12, 50_000u64);
    let (mut stream, offset) = mouse_stream(2_000_000, gain, lag);
    stream.run(1_500_000, &offset, |_| None);
    // The request's model first, unlocked.
    assert!(!stream.models[0].1.locked());
    let (at, model) = stream.locked(|m| m.mouse_locked).expect("a locked model");
    assert!(at < 1_000_000, "locked at {at} us");
    assert!(near(model.mouse_gain[0], gain * SCALE, 0.05), "{model:?}");
    assert!(!model.stick_locked);
    assert!((40_000..=72_000).contains(&model.lag_us), "{model:?}");
    assert!(!stream.host.calibrator.locked());
    // The tags and every frame's meta carry the generation of the model the client has.
    let generation = stream.model().generation;
    assert_eq!(stream.tags.as_ref().unwrap().model_generation, generation);
    assert_eq!(stream.metas.len(), stream.frame as usize);
    let meta = stream.meta();
    assert_eq!(meta.model_generation, generation);
    assert!(meta.confidence() > 0.9, "{meta:?}");
    assert!(!meta.has(meta_flags::GYRO_LOCKED) && !meta.has(meta_flags::PRIOR_WARM_LOCKED));
    assert_eq!(
        (meta.edge_fade_strength, meta.hud_guard),
        (DEFAULT_EDGE_FADE, DEFAULT_HUD_GUARD)
    );
    // And the statistics and the prior show it.
    assert_eq!(stream.host.status().model, Some(stream.model()));
    let prior = stream.host.prior_v2().expect("a prior");
    assert!(near(prior.base.mouse_gain.unwrap()[0], gain * SCALE, 0.05));
    assert_eq!(prior.gyro_gain, None);
}

#[test]
fn a_cold_stick_lock_reaches_the_client_within_a_second() {
    let (gain, lag, curve) = (-60.0, 34_000u64, (0.20f32, 1.5f32));
    let history = stick_flicks(2_000_000);
    let offset = |t: u64| {
        let turned = history.stick_integral(0, t.saturating_sub(lag), curve.0, curve.1);
        [gain * turned[0], gain * turned[1]]
    };
    let inputs = stick_states(2_000_000)
        .into_iter()
        .map(|(t, stick)| (t, Input::Stick(stick)))
        .collect();
    let mut stream = Stream::new(request(None, 0), inputs);
    stream.run(1_500_000, &offset, |_| None);
    let (at, model) = stream.locked(|m| m.stick_locked).expect("a locked model");
    assert!(at < 1_000_000, "locked at {at} us");
    assert!(near(model.stick_gain[0], gain * SCALE, 0.1), "{model:?}");
    assert!(!model.mouse_locked);
    // Neighbouring curves fit almost alike at first; the flicks tell them apart.
    let model = stream.model();
    assert_eq!(
        (model.stick_deadzone, model.stick_exponent),
        curve,
        "{model:?}"
    );
    assert!(near(model.stick_gain[0], gain * SCALE, 0.1), "{model:?}");
}

#[test]
fn a_cold_gyro_lock_reaches_the_client_within_a_second() {
    let (gain, lag) = (-110.0, 45_000u64);
    let offset = gyro_offset(2_000_000, false, gain, lag);
    let mut stream = Stream::new(
        request(Some(YawSource::Auto), 0),
        gyro_inputs(2_000_000, false),
    );
    stream.run(1_500_000, &offset, |_| None);
    let at = stream
        .meta_from(0, |m| m.has(meta_flags::GYRO_LOCKED))
        .expect("a gyro lock");
    assert!(at < 1_000_000, "locked at {at} us");
    let meta = stream.meta();
    assert!(near(meta.gyro_gain[0], gain * SCALE, 0.05), "{meta:?}");
    // A pad held level turns by its y axis; the readings are counted as the client counts.
    assert!(!meta.has(meta_flags::GYRO_YAW_Z));
    assert!(meta.gyro_seq > 300 && meta.gyro_held_us < 4_000, "{meta:?}");
    assert!(meta.confidence() > 0.9, "{meta:?}");
    assert!(meta.omega_mrad_s != [0, 0]);
    // The model has no gyro: the mouse and stick stay unlocked.
    assert!(stream.models.iter().all(|(_, m)| !m.locked()));
}

#[test]
fn an_upright_gyro_is_found_on_z_and_its_prior_locks_the_next_stream_at_once() {
    let (gain, lag) = (-110.0, 45_000u64);
    let offset = gyro_offset(3_000_000, true, gain, lag);
    let mut stream = Stream::new(
        request(Some(YawSource::Auto), 0),
        gyro_inputs(3_000_000, true),
    );
    stream.run(1_500_000, &offset, |_| None);
    let at = stream
        .meta_from(0, |m| {
            m.has(meta_flags::GYRO_LOCKED) && m.has(meta_flags::GYRO_YAW_Z)
        })
        .expect("a gyro lock on z");
    assert!(at < 1_000_000, "locked at {at} us");
    assert!(near(stream.meta().gyro_gain[0], gain * SCALE, 0.05));
    let prior = stream.host.prior_v2().expect("a prior");
    assert_eq!(prior.gyro_yaw_z, Some(true));
    assert!(
        near(prior.gyro_gain.unwrap()[0], gain * SCALE, 0.05),
        "{prior:?}"
    );
    // The next stream of the game starts from it.
    let mut next = Stream::new(
        request(Some(YawSource::Auto), 0),
        gyro_inputs(3_000_000, true),
    );
    next.host.set_prior_v2(prior);
    next.run(600_000, &offset, |_| None);
    assert!(
        next.metas
            .iter()
            .all(|(_, m)| m.has(meta_flags::GYRO_YAW_Z))
    );
    let at = next
        .meta_from(0, |m| {
            m.has(meta_flags::GYRO_LOCKED) && m.has(meta_flags::PRIOR_WARM_LOCKED)
        })
        .expect("a warm lock");
    assert!(at < 250_000, "locked at {at} us");
}

#[test]
fn a_warm_prior_locks_within_a_quarter_second() {
    let (gain, lag) = (-0.12, 40_000u64);
    let (mut stream, offset) = mouse_stream(1_000_000, gain, lag);
    // As the stream's worker hands it over: after the request.
    stream.host.set_prior_v2(PriorV2 {
        base: Prior {
            mouse_gain: Some([(gain * SCALE) as f32; 2]),
            mouse_lag_us: Some(48_000),
            picture_width: PICTURE.0,
            picture_height: PICTURE.1,
            ..Prior::default()
        },
        ..PriorV2::default()
    });
    stream.run(600_000, &offset, |_| None);
    let (at, model) = stream.locked(|m| m.mouse_locked).expect("a locked model");
    assert!(at < 250_000, "locked at {at} us");
    assert_eq!(model.lag_us, 48_000);
    assert!(
        stream
            .meta_from(at, |m| m.has(meta_flags::PRIOR_WARM_LOCKED))
            .is_some_and(|t| t == at)
    );
}

#[test]
fn a_cut_or_the_pointer_drops_the_confidence_within_80_ms() {
    let (gain, lag) = (-0.12, 40_000u64);
    let (mut stream, offset) = mouse_stream(3_000_000, gain, lag);
    stream.run(1_200_000, &offset, |_| None);
    assert!(stream.meta().confidence() > 0.9);
    let cut_at = stream.next_capture();
    let cut = Scene {
        histogram: 0.1,
        correlation: 0.0,
    };
    stream.run(1_600_000, &offset, |t| (t == cut_at).then_some(cut));
    let dropped = stream
        .meta_from(cut_at, |m| m.confidence() < 0.1)
        .expect("a drop");
    assert!(
        dropped - cut_at <= 80_000,
        "{dropped} after a cut at {cut_at}"
    );
    assert!(
        stream
            .meta_from(cut_at, |m| m.has(meta_flags::SCENE_CUT))
            .is_some_and(|t| t == dropped)
    );
    // Back once the cut's hold ends.
    assert!(stream.meta().confidence() > 0.9, "{:?}", stream.meta());
    let shown_at = stream.next_capture();
    stream.host.on_cursor(true);
    stream.run(shown_at + 100_000, &offset, |_| None);
    let dropped = stream
        .meta_from(shown_at, |m| m.confidence() < 0.1)
        .expect("a drop");
    assert!(
        dropped - shown_at <= 80_000,
        "{dropped} after the pointer at {shown_at}"
    );
    assert!(stream.meta().has(meta_flags::CURSOR_VISIBLE_PAUSE));
    stream.host.on_cursor(false);
    stream.run(shown_at + 500_000, &offset, |_| None);
    assert!(stream.meta().confidence() > 0.9, "{:?}", stream.meta());
    assert!(!stream.meta().has(meta_flags::CURSOR_VISIBLE_PAUSE));
}

#[test]
fn the_request_limits_the_shift_and_a_stop_ends_the_metas() {
    let limit = |milli| {
        let mut stream = Stream::new(request(None, milli), Vec::new());
        stream.run(50_000, &|_| [0.0; 2], |_| None);
        stream.model().max_offset
    };
    let close = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.5 && (a[1] - b[1]).abs() < 0.5;
    assert!(close(limit(100), [192.0, 108.0]), "{:?}", limit(100));
    // None asked: the host's 15%.
    assert!(close(limit(0), [288.0, 162.0]), "{:?}", limit(0));
    let mut stream = Stream::new(request(None, 0), Vec::new());
    stream.run(50_000, &|_| [0.0; 2], |_| None);
    let stop = RequestV2::new(FrameWarpRequest {
        enabled: false,
        controller: None,
        mask_max_width: 0,
        lens: false,
    });
    assert_eq!(stream.host.on_request(&stop.encode()), Some(false));
    assert!(stream.host.v2().is_none());
    stream.host.tag(99, 60_000);
    assert_eq!(stream.host.take_meta(), None);
    assert_eq!(stream.host.take_model(), None);
}

#[test]
fn a_version_1_prior_reads_and_a_version_2_one_round_trips() {
    let saved = r#"{"mouse_gain":[0.9,0.9],"mouse_lag_us":40000,"stick_gain":null,
        "stick_lag_us":null,"stick_deadzone":null,"stick_exponent":null,"focal":960.0,
        "picture_width":1920,"picture_height":1080}"#;
    let prior: PriorV2 = serde_json::from_str(saved).unwrap();
    assert_eq!(prior.base.mouse_gain, Some([0.9, 0.9]));
    assert_eq!(prior.base.focal, Some(960.0));
    assert_eq!(
        (prior.gyro_gain, prior.gyro_yaw_z, prior.confident_at),
        (None, None, None)
    );
    let full = PriorV2 {
        gyro_gain: Some([-825.0, -800.0]),
        gyro_lag_us: Some(45_000),
        gyro_yaw_z: Some(true),
        confident_at: Some(1_700_000_000),
        ..prior
    };
    let json = serde_json::to_string(&full).unwrap();
    assert_eq!(serde_json::from_str::<PriorV2>(&json).unwrap(), full);
    // Flat: a reader of the calibrator's prior alone reads the same entry.
    assert_eq!(serde_json::from_str::<Prior>(&json).unwrap(), full.base);
    // A gain out of bounds is not started from.
    let mut host = FrameWarpHost::new(PICTURE);
    host.set_prior_v2(PriorV2 {
        gyro_gain: Some([f32::INFINITY, 0.0]),
        ..full
    });
    assert_eq!(host.prior_v2().unwrap().gyro_gain, None);
}

#[test]
fn fifteen_seconds_of_stillness_preserves_v2_lock_and_avoids_twitch_gain_jump() {
    let (gain, lag) = (-0.12, 48_000u64);
    let turn_end = 1_500_000u64;
    let still_end = 17_000_000u64;
    let history = mouse_turns(turn_end);
    let mut inputs = mouse_inputs(turn_end);
    // Small single-count twitch after 15.5 seconds of complete stillness.
    inputs.push((still_end + 10_000, Input::Mouse(2, 0)));
    let mut stream = Stream::new(request(None, 0), inputs);

    let offset = |t: u64| {
        let clamped = t.saturating_sub(lag).min(turn_end);
        let (x, y) = history.mouse_at(clamped);
        let mut out = [gain * x as f64, gain * y as f64];
        // Inject an opposite-sign noisy measurement right after the post-stillness twitch.
        if t >= still_end + lag + 10_000 {
            out[0] += 2.0;
        }
        out
    };

    // Lock over initial turns.
    stream.run(turn_end, &offset, |_| None);
    let locked_model = stream.model();
    assert!(locked_model.mouse_locked, "{locked_model:?}");
    assert!(near(locked_model.mouse_gain[0], gain * SCALE, 0.05));

    // Stream 15.5 seconds of stillness + post-stillness noisy twitch.
    stream.run(still_end + 200_000, &offset, |_| None);
    let v2 = stream.host.v2().expect("v2 active");
    assert!(v2.any_locked(), "lock dropped during stillness");
    assert!(v2.locked_fits()[0].is_some(), "mouse lock dropped");
    assert!(
        stream.meta().confidence() > 0.9,
        "confidence dropped during stillness: {:?}",
        stream.meta()
    );
    let final_model = stream.model();
    assert!(final_model.mouse_locked, "{final_model:?}");
    assert!(
        near(final_model.mouse_gain[0], gain * SCALE, 0.08),
        "gain exploded after stillness twitch: {final_model:?}"
    );
}

#[test]
fn staged_chunks_and_lens_offload_matches_synchronous_learning_for_stick_and_gyro() {
    let (stick_gain, stick_lag, curve) = (-55.0, 32_000u64, (0.15f32, 1.0f32));
    let (gyro_gain, gyro_lag) = (-105.0, 44_000u64);
    let end = 1_600_000u64;

    let stick_hist = stick_flicks(end + 200_000);
    let axes = GyroAxes {
        yaw: YawSource::Auto,
        ..GyroAxes::default()
    };
    let mut gyro_hist = GyroHistory::new(Some(0), axes);
    gyro_turns(end + 200_000, false, &mut |n, k, xyz, t| {
        gyro_hist.on_motion(n, k, xyz, t);
    });

    let mut inputs: Vec<(u64, Input)> = stick_states(end + 200_000)
        .into_iter()
        .map(|(t, s)| (t, Input::Stick(s)))
        .collect();
    inputs.extend(gyro_inputs(end + 200_000, false));
    inputs.sort_by_key(|(t, _)| *t);

    let offset = |t: u64| {
        let s = stick_hist.stick_integral(0, t.saturating_sub(stick_lag), curve.0, curve.1);
        let g = gyro_hist.angle(0, t.saturating_sub(gyro_lag), false);
        [
            stick_gain * s[0] + gyro_gain * g[0],
            stick_gain * s[1] + gyro_gain * g[1],
        ]
    };

    let mut sync_stream = Stream::new(request(Some(YawSource::Auto), 0), inputs.clone());
    sync_stream.run(end, &offset, |_| None);

    // Run identical inputs through `stage_measured` + `fit_job` + `publish_fit` (the production
    // lock-free worker pattern).
    let mut staged_host = FrameWarpHost::new(PICTURE);
    assert_eq!(
        staged_host.on_request(&request(Some(YawSource::Auto), 0).encode()),
        Some(true)
    );
    let mut next = 0usize;
    let mut last: Option<(u64, [f64; 2])> = None;
    let mut t = FIRST_CAPTURE_US;
    let mut jobs_run = 0usize;
    while t < end {
        while let Some(&(at, input)) = inputs.get(next).filter(|(at, _)| *at <= t) {
            match input {
                Input::Mouse(dx, dy) => staged_host.on_mouse(dx, dy, at),
                Input::Stick(stick) => staged_host.on_controller(0, stick, at),
                Input::Gyro(xyz) => staged_host.on_motion(0, GYRO_KIND, xyz, at),
            }
            next += 1;
        }
        let cur = offset(rendered(t));
        if let Some((t0, before)) = last {
            let moved = [cur[0] - before[0], cur[1] - before[1]];
            let measured = Measured {
                size: staged_host.thumbnail,
                at_us: t,
                shift: Some((t0, Motion::uniform(moved[0] as f32, moved[1] as f32, 0.9))),
                resets: staged_host.resets.thumbnail,
                scene: None,
            };
            let locked_before = staged_host.v2().unwrap().locked_fits();
            assert!(staged_host.stage_measured(&measured, t));
            // Staging alone never mutates the learners synchronously under the lock.
            assert_eq!(staged_host.v2().unwrap().locked_fits(), locked_before);
            if let Some(job) = staged_host.fit_job(t) {
                let fitted = job.run();
                staged_host.publish_fit(fitted);
                jobs_run += 1;
            }
        }
        last = Some((t, cur));
        let _ = staged_host.take_model();
        t += FRAME_US;
    }

    assert!(jobs_run > 0, "staged chunks must drive FitJob runs");
    let sync_fits = sync_stream.host.v2().unwrap().locked_fits();
    let staged_fits = staged_host.v2().unwrap().locked_fits();
    assert!(
        staged_fits[1].is_some(),
        "stick failed to lock: {staged_fits:?}"
    );
    assert!(
        staged_fits[2].is_some(),
        "gyro failed to lock: {staged_fits:?}"
    );
    let (sync_s, staged_s) = (sync_fits[1].unwrap(), staged_fits[1].unwrap());
    let (sync_g, staged_g) = (sync_fits[2].unwrap(), staged_fits[2].unwrap());
    assert!(
        (staged_s.gain[0] - sync_s.gain[0]).abs() < 1e-9,
        "{staged_s:?} vs {sync_s:?}"
    );
    assert_eq!(staged_s.lag_us, sync_s.lag_us);
    assert!(
        (staged_g.gain[0] - sync_g.gain[0]).abs() < 1e-9,
        "{staged_g:?} vs {sync_g:?}"
    );
    assert_eq!(staged_g.lag_us, sync_g.lag_us);
}

#[test]
fn v2_rescale_scales_thumbnail_gains_by_thumbnail_ratio_not_picture_ratio() {
    let req = RequestV2::new(FrameWarpRequest {
        enabled: true,
        controller: Some(0),
        mask_max_width: 480,
        lens: true,
    });
    let mut learners = V2Learners::new(&req, [1920.0, 1080.0], [256.0, 144.0]);
    assert_eq!(learners.thumb, [256.0, 144.0]);

    // Picture-only change (1080p -> 4K) preserves tracked thumbnail scale `[256, 144]`.
    learners.rescale([3840.0, 2160.0], [256.0, 144.0]);
    assert_eq!(learners.thumb, [256.0, 144.0]);

    // Thumbnail change (256x144 -> 128x72) updates `thumb` independently of picture size.
    learners.rescale([3840.0, 2160.0], [128.0, 72.0]);
    assert_eq!(learners.thumb, [128.0, 72.0]);

    // FrameWarpHost initializes v2_thumb dynamically on measured thumbnails and rescales cleanly.
    let mut host = FrameWarpHost::new((1920, 1080));
    host.set_prior(Prior {
        mouse_gain: Some([1.0, 1.0]),
        mouse_lag_us: Some(20_000),
        focal: Some(960.0),
        picture_width: 1920,
        picture_height: 1080,
        ..Prior::default()
    });
    assert_eq!(host.on_request(&req.encode()), Some(true));
    assert!(host.take_model().is_some());
    host.on_mouse(60, 0, 0);
    assert!(host.on_measured(
        &Measured {
            size: (256, 144),
            at_us: 16_667,
            shift: Some((
                0,
                Motion {
                    dx: 60.0 * 256.0 / 1920.0,
                    dy: 0.0,
                    confidence: 0.95,
                    cells: [None; crate::frame_warp::motion::CELLS],
                }
            )),
            resets: host.resets.thumbnail,
            scene: None,
        },
        16_667
    ));
    assert_eq!(host.v2_thumb(), [256.0, 144.0]);
    for i in 2..=12u64 {
        let t = i * 16_667;
        host.on_mouse(60, 0, t - 20_000);
        assert!(host.on_measured(
            &Measured {
                size: (128, 72),
                at_us: t,
                shift: Some((
                    t - 16_667,
                    Motion {
                        dx: 60.0 * 128.0 / 1920.0,
                        dy: 0.0,
                        confidence: 0.95,
                        cells: [None; crate::frame_warp::motion::CELLS],
                    }
                )),
                resets: host.resets.thumbnail,
                scene: None,
            },
            t
        ));
    }
    assert_eq!(host.v2_thumb(), [128.0, 72.0]);
    if let Some(job) = host.fit_job(300_000) {
        host.publish_fit(job.run());
    }
    let decoded = Model::decode(&host.take_model().expect("model after thumb resize"))
        .expect("valid v2 model");
    assert!(
        (decoded.mouse_gain[0] - 1.0).abs() < 0.05,
        "mouse_gain should stay ~1.0 after 256x144 -> 128x72 thumb rescale, got {:?}",
        decoded.mouse_gain
    );
}

#[test]
fn prior_v2_rescales_and_saves_newly_locked_fits_across_resolution_change() {
    let saved = PriorV2 {
        base: Prior {
            mouse_gain: Some([-0.12, -0.12]),
            mouse_lag_us: Some(48_000),
            focal: Some(960.0),
            picture_width: 1920,
            picture_height: 1080,
            ..Prior::default()
        },
        gyro_gain: Some([-400.0, -400.0]),
        gyro_lag_us: Some(40_000),
        gyro_yaw_z: Some(true),
        confident_at: None,
    };
    let inputs = stick_states(1_600_000)
        .into_iter()
        .map(|(t, s)| (t, Input::Stick(s)))
        .collect();
    let mut stream = Stream::new(request(None, 0), inputs);
    stream.host.set_picture((3840, 2160), (0, 0, 3840, 2160));
    stream.host.set_prior_v2(saved);

    let stick_hist = stick_flicks(1_800_000);
    let (stick_gain, stick_lag) = (-110.0, 36_000u64);
    let offset = |t: u64| {
        let s = stick_hist.stick_integral(0, t.saturating_sub(stick_lag), 0.15, 1.0);
        [stick_gain * s[0], stick_gain * s[1]]
    };
    stream.run(1_500_000, &offset, |_| None);

    assert!(
        stream.host.v2().unwrap().locked_fits()[1].is_some(),
        "v2 stick fit should lock"
    );
    let updated = stream.host.prior_v2().expect("prior_v2 present");
    assert_eq!(
        (updated.base.picture_width, updated.base.picture_height),
        (3840, 2160)
    );
    assert!(
        updated.base.stick_gain.is_some(),
        "newly learned stick fit must not be discarded across resolution change"
    );
    assert!(
        (updated.base.mouse_gain.unwrap()[0] - (-0.24)).abs() < 1e-4,
        "saved mouse gain must rescale from 1080p to 4K: {:?}",
        updated.base.mouse_gain
    );
    assert!(
        (updated.base.focal.unwrap() - 1920.0).abs() < 1e-2,
        "saved focal length must rescale from 1080p to 4K: {:?}",
        updated.base.focal
    );
    assert!(
        (updated.gyro_gain.unwrap()[0] - (-800.0)).abs() < 1e-2,
        "saved gyro gain must rescale from 1080p to 4K: {:?}",
        updated.gyro_gain
    );
}

#[test]
fn scene_cut_clears_omega_and_camera_moving_without_corrupting_locked_gain() {
    let (gain, lag) = (-0.12, 48_000u64);
    let (mut stream, offset) = mouse_stream(2_500_000, gain, lag);
    stream.run(1_200_000, &offset, |_| None);
    let before = stream.model();
    assert!(before.mouse_locked);
    assert!(stream.host.camera_moving(stream.next_capture()));
    assert_ne!(stream.meta().omega_mrad_s, [0, 0]);

    // Inject a massive bogus motion spike on a scene cut frame.
    let cut_at = stream.next_capture();
    let prev = stream.last.unwrap().1;
    let cut = Scene {
        histogram: 0.05,
        correlation: 0.0,
    };
    stream.capture(cut_at, [prev[0] + 180.0, prev[1] - 90.0], Some(cut));

    assert!(
        !stream.host.camera_moving(cut_at),
        "scene cut must clear camera_moving so GPU HUD pass does not compare across scenes"
    );
    assert_eq!(
        stream.meta().omega_mrad_s,
        [0, 0],
        "scene cut must zero stale camera omega"
    );
    assert!(stream.meta().has(meta_flags::SCENE_CUT));
    assert!(
        stream.meta().confidence() < 0.1,
        "scene cut drops confidence immediately"
    );
    // Locked gain must stay untouched by the bogus cross-scene motion.
    let after = stream.model();
    assert!(after.mouse_locked);
    assert!(
        (after.mouse_gain[0] - before.mouse_gain[0]).abs() < 1e-3,
        "gain changed across scene cut: {before:?} -> {after:?}"
    );
}

#[test]
fn moving_mouse_in_cursor_visible_menu_preserves_locked_gain_and_resumes_cleanly() {
    let (gain, lag) = (-0.12, 48_000u64);
    let (mut stream, offset) = mouse_stream(4_000_000, gain, lag);
    stream.run(1_200_000, &offset, |_| None);
    let locked = stream.model();
    assert!(locked.mouse_locked);
    assert!(near(locked.mouse_gain[0], gain * SCALE, 0.05));

    // Open a pause menu: OS pointer becomes visible and the player moves the mouse for 1.5 s
    // while the 3D scene behind the menu stands completely still.
    let menu_start = stream.next_capture();
    let frozen = offset(rendered(menu_start));
    stream.host.on_cursor(true);
    stream.run(menu_start + 1_500_000, &|_| frozen, |_| None);

    assert!(stream.meta().has(meta_flags::CURSOR_VISIBLE_PAUSE));
    assert!(stream.meta().confidence() < 0.1);
    assert!(
        stream.host.v2().unwrap().locked_fits()[0].is_some(),
        "locked mouse fit must stay frozen instead of being wiped by menu cursor motion"
    );

    // Close the pause menu: camera turns resume from the frozen world offset and confirm quickly.
    let resume_at = stream.next_capture();
    let resume_base = offset(rendered(resume_at));
    stream.host.on_cursor(false);
    stream.run(
        resume_at + 400_000,
        &|t| {
            let cur = offset(t);
            [
                frozen[0] + (cur[0] - resume_base[0]),
                frozen[1] + (cur[1] - resume_base[1]),
            ]
        },
        |_| None,
    );
    assert!(
        stream.meta().confidence() > 0.9,
        "confidence must recover quickly after closing menu: {:?}",
        stream.meta()
    );
    let resumed = stream.model();
    assert!(resumed.mouse_locked);
    assert!(
        near(resumed.mouse_gain[0], gain * SCALE, 0.06),
        "mouse gain drifted during menu visit: {resumed:?}"
    );
}

#[test]
fn portrait_stream_placement_respects_max_mask_edge_on_both_axes() {
    let mut host = FrameWarpHost::new((1920, 3840));
    let req = RequestV2::new(FrameWarpRequest {
        enabled: true,
        controller: None,
        mask_max_width: 2048,
        lens: true,
    });
    assert_eq!(host.on_request(&req.encode()), Some(true));
    let placement = host.placement();
    assert!(
        placement.mask.0 <= rubylight_protocol::frame_warp::MAX_MASK_EDGE
            && placement.mask.1 <= rubylight_protocol::frame_warp::MAX_MASK_EDGE,
        "portrait mask exceeded protocol MAX_MASK_EDGE: {placement:?}"
    );
    assert_eq!(placement.mask, (960, 1920));
}

#[test]
fn joint_stick_gyro_unlocks_on_zero_input_motion_and_discriminates_wrong_lags() {
    let (stick_gain, gyro_gain, lag) = (-60.0, -110.0, 40_000u64);
    let curve = (0.15f32, 1.0f32);
    // Start with a 250 ms quiet lead-in before the simultaneous stick + gyro burst so wrong
    // candidate lags (e.g. > 40 ms) genuinely see zero stick & gyro input while the true lag
    // is excited — exercising `Excitation::ThisAxis` instead of returning `None`.
    let burst_start = 250_000u64;
    let active_end = 2_000_000u64;
    let total_end = 3_500_000u64;

    let mut inputs: Vec<(u64, Input)> = Vec::new();
    let mut stick_hist = InputHistory::new(Some(0));
    let axes = GyroAxes {
        yaw: YawSource::Y,
        ..GyroAxes::default()
    };
    let mut gyro_hist = GyroHistory::new(Some(0), axes);
    inputs.push((0, Input::Stick((0, 0))));
    inputs.push((0, Input::Gyro([0.0, 0.0, 0.0])));
    stick_hist.on_controller(0, (0, 0), 0);
    gyro_hist.on_motion(0, GYRO_KIND, [0.0, 0.0, 0.0], 0);
    let mut t = burst_start;
    while t <= active_end {
        let sec = (t - burst_start) as f64 / 1e6;
        // Independent frequencies keep stick and gyro non-collinear while both stay active.
        // Gyro readings are in degrees per second (`GyroHistory::on_motion`).
        let sx = (18_000.0 * (std::f64::consts::TAU * 1.3 * sec).sin() + 6_000.0) as i16;
        let sy = (16_000.0 * (std::f64::consts::TAU * 0.9 * sec).cos()) as i16;
        let pitch = (45.0 * (std::f64::consts::TAU * 1.7 * sec).sin()) as f32;
        let yaw = (120.0 * (std::f64::consts::TAU * 2.1 * sec).cos() + 20.0) as f32;
        inputs.push((t, Input::Stick((sx, sy))));
        inputs.push((t, Input::Gyro([pitch, yaw, 0.0])));
        stick_hist.on_controller(0, (sx, sy), t);
        gyro_hist.on_motion(0, GYRO_KIND, [pitch, yaw, 0.0], t);
        t += 4_000;
    }
    // Centre stick and zero gyro after `active_end`.
    inputs.push((active_end + 4_000, Input::Stick((0, 0))));
    inputs.push((active_end + 4_000, Input::Gyro([0.0, 0.0, 0.0])));
    stick_hist.on_controller(0, (0, 0), active_end + 4_000);
    gyro_hist.on_motion(0, GYRO_KIND, [0.0, 0.0, 0.0], active_end + 4_000);

    // Total lag from input to capture is `lag` (feed `capture` directly with `t`, no extra
    // render offset, so the true lag lands squarely on the 8 ms joint grid).
    let active_offset = |t_us: u64| {
        let s = stick_hist.stick_integral(0, t_us.saturating_sub(lag), curve.0, curve.1);
        let g = gyro_hist.angle(0, t_us.saturating_sub(lag), false);
        [
            stick_gain * s[0] + gyro_gain * g[0],
            stick_gain * s[1] + gyro_gain * g[1],
        ]
    };

    let mut stream = Stream::new(request(Some(YawSource::Y), 0), inputs.clone());
    let mut cap_t = FIRST_CAPTURE_US;
    while cap_t < active_end {
        stream.capture(cap_t, active_offset(cap_t), None);
        cap_t += FRAME_US;
    }

    let v2 = stream.host.v2().expect("v2 active");
    let joint = &v2.learners.as_ref().expect("learners present").joint_sg[0];
    let s_fit = joint
        .stick_locked_fit()
        .expect("joint stick fit should lock during simultaneous stick+gyro motion");
    let g_fit = joint
        .gyro_locked_fit()
        .expect("joint gyro fit should lock during simultaneous stick+gyro motion");
    assert_eq!(s_fit.lag_us, lag, "joint stick lag mismatch: {s_fit:?}");
    assert_eq!(g_fit.lag_us, lag, "joint gyro lag mismatch: {g_fit:?}");
    assert!(
        v2.stick_scratch.buffer_ptrs_and_caps().1 > 0,
        "stick scratch buffers should be populated and retained across active chunks"
    );

    // Mouse interference guard: moving the mouse while stick & gyro are zero must still return
    // `None` from the joint callback so mouse turns do not trigger false zero-input misses.
    let mut mouse_guarded = Stream::new(request(Some(YawSource::Y), 0), inputs);
    let mut mt = FIRST_CAPTURE_US;
    while mt < active_end {
        mouse_guarded.capture(mt, active_offset(mt), None);
        mt += FRAME_US;
    }
    let guard_start = mouse_guarded.next_capture();
    let guard_base = active_offset(guard_start);
    let mut t_mouse = guard_start;
    while t_mouse < guard_start + 500_000 {
        mouse_guarded
            .host
            .on_mouse(30, 0, t_mouse.saturating_sub(lag));
        let dt_s = (t_mouse - guard_start) as f64 / 1e6;
        mouse_guarded.capture(t_mouse, [guard_base[0] + 180.0 * dt_s, guard_base[1]], None);
        t_mouse += FRAME_US;
    }
    assert!(
        mouse_guarded
            .host
            .v2()
            .unwrap()
            .learners
            .as_ref()
            .unwrap()
            .joint_sg[0]
            .stick_locked_fit()
            .is_some(),
        "mouse motion must remain guarded and must not unlock joint stick+gyro"
    );

    // Cutscene / camera-on-rails: stick and gyro are completely zero while the camera pans
    // steadily. Passing `Some(([0.0; 2], [0.0; 2]))` lets `JointStickGyro::check` count
    // `UNLOCK_MISSES` and unlock instead of staying stuck locked forever.
    let rail_start = stream.next_capture() + 250_000;
    let rail_base = active_offset(active_end);
    let mut t_rail = stream.next_capture();
    while t_rail < total_end {
        let pos = if t_rail < rail_start {
            rail_base
        } else {
            let dt_s = (t_rail - rail_start) as f64 / 1e6;
            [rail_base[0] + 200.0 * dt_s, rail_base[1] + 90.0 * dt_s]
        };
        stream.capture(t_rail, pos, None);
        t_rail += FRAME_US;
    }
    let joint_after = &stream
        .host
        .v2()
        .unwrap()
        .learners
        .as_ref()
        .unwrap()
        .joint_sg[0];
    assert!(
        joint_after.stick_locked_fit().is_none() && joint_after.gyro_locked_fit().is_none(),
        "joint stick+gyro must unlock during zero-input camera-on-rails motion: stick={:?} gyro={:?}",
        joint_after.stick_locked_fit(),
        joint_after.gyro_locked_fit()
    );
}
