use super::*;

fn mode(width: u32, height: u32, fps: u32) -> Mode {
    Mode {
        width,
        height,
        fps_millihz: fps * 1000,
    }
}

fn config(max_bitrate: i64) -> Config {
    let mut config = Config::default();
    if max_bitrate != 0 {
        config
            .values
            .insert("max_bitrate".into(), max_bitrate.to_string());
    }
    config
}

/// A launch that carried no bitrate its user set: a request's is the encoder's own.
fn stock() -> &'static Negotiated {
    static STOCK: std::sync::OnceLock<Negotiated> = std::sync::OnceLock::new();
    STOCK.get_or_init(Negotiated::default)
}

/// A stream as it launched for a client whose user set `configured` Kbps, with stereo audio
/// at high quality.
fn launched(configured: u32, codec: u8) -> Negotiated {
    launched_under(configured, codec, &Config::default())
}

/// [`launched`] on a host configured as `config` then.
fn launched_under(configured: u32, codec: u8, config: &Config) -> Negotiated {
    let mut stream = Negotiated {
        configured_bitrate_kbps: configured,
        codec,
        audio_quality: true,
        ..Negotiated::default()
    };
    crate::stream_policy::apply(&mut stream, 60_000, config);
    stream
}

fn fec(percentage: u8) -> Config {
    let mut config = Config::default();
    config
        .values
        .insert("fec_percentage".into(), percentage.to_string());
    config
}

fn stream() -> Stream<'static> {
    Stream {
        bitrate_kbps: 20_000,
        launched: stock(),
        fps_millihz: 60_000,
        requested: mode(1920, 1080, 60),
        fps_ceiling_millihz: 144_000,
        fps_refusal: None,
    }
}

fn request(serial: u32, bitrate_kbps: u32, fps: u32) -> RateChangeRequest {
    RateChangeRequest {
        serial,
        bitrate_kbps,
        fps_millihz: fps * 1000,
    }
}

#[test]
fn the_launch_parameter_is_off_unless_asked_and_refuses_other_values() {
    let options = |value: Option<&str>| {
        value
            .map(|value| (LAUNCH_PARAMETER.to_owned(), value.to_owned()))
            .into_iter()
            .collect::<BTreeMap<_, _>>()
    };
    assert!(!launch_choice(&options(None)).unwrap());
    assert!(!launch_choice(&options(Some("0"))).unwrap());
    assert!(launch_choice(&options(Some("1"))).unwrap());
    for bad in ["", "2", "true", " 1"] {
        assert_eq!(
            launch_choice(&options(Some(bad))).unwrap_err().to_string(),
            "invalid rlRateChange",
            "{bad:?}"
        );
    }
}

#[test]
fn the_rate_ceiling_follows_the_encoder_probe_at_the_stream_size() {
    let mbs_1080p = 120 * 68;
    // 1080p at exactly 240 fps, and the rounding of a 1366-wide picture.
    assert_eq!(
        fps_ceiling_millihz(mbs_1080p * 240, 1920, 1080, 60_000, 60_000),
        240_000
    );
    assert_eq!(
        fps_ceiling_millihz(86 * 48 * 100, 1366, 768, 60_000, 60_000),
        100_000
    );
    // The same encoder at 4K: under a quarter of it.
    assert_eq!(
        fps_ceiling_millihz(mbs_1080p * 240, 3840, 2160, 30_000, 30_000),
        60_444
    );
    // Never below the running rate, never above the protocol's.
    assert_eq!(fps_ceiling_millihz(1, 3840, 2160, 120_000, 60_000), 120_000);
    assert_eq!(
        fps_ceiling_millihz(u64::MAX, 640, 480, 60_000, 60_000),
        MAX_FPS_MILLIHZ
    );
    // Unknown throughput: 60 fps, or the launch rate if that was higher.
    assert_eq!(fps_ceiling_millihz(0, 1920, 1080, 30_000, 30_000), 60_000);
    assert_eq!(fps_ceiling_millihz(0, 1920, 1080, 60_000, 120_000), 120_000);
    assert_eq!(fps_ceiling_millihz(0, 1920, 1080, 90_000, 30_000), 90_000);
}

#[test]
fn bitrates_are_capped_by_the_device_and_the_runtime_cap() {
    let applied = decide(&request(1, 40_000, 0), &stream(), &config(0));
    assert_eq!(applied.bitrate_kbps, Some(40_000));
    assert_eq!(applied.switch_to, None, "the rate stays");
    assert_eq!(
        applied.result,
        RateChangeResult {
            serial: 1,
            bitrate_kbps: 40_000,
            fps_millihz: 60_000,
            bitrate: Outcome::APPLIED,
            fps: Outcome::UNCHANGED,
        }
    );
    let device = decide(&request(2, 80_000, 0), &stream(), &config(50_000));
    assert_eq!(device.bitrate_kbps, Some(50_000));
    assert_eq!(device.result.bitrate_kbps, 50_000);
    assert_eq!(device.result.bitrate, Outcome::clamped(Reason::HostLimit));
    let high_hevc = decide(&request(3, 900_000, 0), &stream(), &config(0));
    assert_eq!(high_hevc.bitrate_kbps, Some(900_000));
    assert_eq!(high_hevc.result.bitrate_kbps, 900_000);
    assert_eq!(high_hevc.result.bitrate, Outcome::APPLIED);
    let runtime = decide(&request(8, 2_500_000, 0), &stream(), &config(0));
    assert_eq!(runtime.bitrate_kbps, Some(2_000_000));
    assert_eq!(runtime.result.bitrate, Outcome::clamped(Reason::HostLimit));
    // PyroWave allows runtime bitrates up to 8 Gbps unless max_bitrate caps it.
    let pyrowave_launch = Negotiated {
        codec: 3,
        ..Negotiated::default()
    };
    let pyrowave_stream = Stream {
        launched: &pyrowave_launch,
        ..stream()
    };
    let fast = decide(&request(4, 900_000, 0), &pyrowave_stream, &config(0));
    assert_eq!(fast.bitrate_kbps, Some(900_000));
    assert_eq!(fast.result.bitrate_kbps, 900_000);
    assert_eq!(fast.result.bitrate, Outcome::APPLIED);
    let fast_high = decide(&request(5, 5_000_000, 0), &pyrowave_stream, &config(0));
    assert_eq!(fast_high.bitrate_kbps, Some(5_000_000));
    assert_eq!(fast_high.result.bitrate_kbps, 5_000_000);
    assert_eq!(fast_high.result.bitrate, Outcome::APPLIED);
    let capped_pyrowave = decide(&request(7, 9_000_000, 0), &pyrowave_stream, &config(0));
    assert_eq!(
        capped_pyrowave.bitrate_kbps,
        Some(crate::rtsp::PYROWAVE_MAX_BITRATE_KBPS)
    );
    assert_eq!(
        capped_pyrowave.result.bitrate,
        Outcome::clamped(Reason::HostLimit)
    );
    let host_capped_pyrowave = decide(&request(6, 900_000, 0), &pyrowave_stream, &config(750_000));
    assert_eq!(host_capped_pyrowave.bitrate_kbps, Some(750_000));
    assert_eq!(
        host_capped_pyrowave.result.bitrate,
        Outcome::clamped(Reason::HostLimit)
    );
    // Lowering is always allowed.
    let low = decide(&request(7, 500, 0), &stream(), &config(50_000));
    assert_eq!(low.bitrate_kbps, Some(500));
    assert_eq!(low.result.bitrate, Outcome::APPLIED);
}

/// Nightjar sends the bitrate its user set at launch, and asks for one mid-stream in the
/// same unit: its stream menu, its automatic bitrate and Keep my bitrate all start from the
/// launch's number. The encoder gets what a launch with the number would have, so the
/// launch's own number keeps it where it runs. Taken as the encoder's own, 20 Mbps raised an
/// encoder running at 14988 Kbps by a third, and an automatic cut of a tenth raised it too.
#[test]
fn a_bitrate_is_in_the_unit_of_the_launch() {
    let launch = launched(20_000, 0);
    assert_eq!(
        launch.bitrate_kbps, 14_988,
        "80 %, less 512 Kbps of audio and 500 of overhead"
    );
    let stream = Stream {
        launched: &launch,
        ..stream()
    };
    let kept = decide(&request(1, 20_000, 0), &stream, &config(0));
    assert_eq!(kept.bitrate_kbps, Some(14_988));
    assert_eq!(
        (kept.result.bitrate_kbps, kept.result.bitrate),
        (20_000, Outcome::APPLIED)
    );
    let cut = decide(&request(2, 18_000, 0), &stream, &config(0));
    assert_eq!(cut.bitrate_kbps, Some(13_388));
    assert_eq!(
        (cut.result.bitrate_kbps, cut.result.bitrate),
        (18_000, Outcome::APPLIED)
    );
    for kbps in [2_000, 10_000, 50_000, 400_000] {
        assert_eq!(
            decide(&request(3, kbps, 0), &stream, &config(0)).bitrate_kbps,
            Some(launched(kbps, 0).bitrate_kbps),
            "{kbps}"
        );
    }
    // The device's cap is on the client's number, as at launch, and the answer says it.
    let capped = decide(&request(4, 20_000, 0), &stream, &config(15_000));
    assert_eq!(
        (capped.result.bitrate_kbps, capped.result.bitrate),
        (15_000, Outcome::clamped(Reason::HostLimit))
    );
    assert_eq!(capped.bitrate_kbps, Some(10_988));
    // PyroWave's number is its whole wire budget: audio with its parity and control come off.
    let wave = launched(100_000, 3);
    let waves = Stream {
        launched: &wave,
        ..stream
    };
    assert_eq!(
        decide(&request(5, 100_000, 0), &waves, &config(0)).bitrate_kbps,
        Some(wave.bitrate_kbps)
    );
    assert_eq!(
        decide(&request(6, 150_000, 0), &waves, &config(0)).bitrate_kbps,
        Some(launched(150_000, 3).bitrate_kbps)
    );
    // A launch without the user's number is asked for the encoder's own.
    assert_eq!(
        decide(&request(7, 20_000, 0), &self::stream(), &config(0)).bitrate_kbps,
        Some(20_000)
    );
    // The stream keeps the FEC it started with, so its share stays what the launch took,
    // whatever `fec_percentage` says by now: at 50 % the launch's own number would halve
    // the picture's bitrate, and at 0 % the stream would send more than was asked for.
    for now in [fec(50), fec(0), fec(90)] {
        assert_eq!(
            decide(&request(8, 20_000, 0), &stream, &now).bitrate_kbps,
            Some(14_988)
        );
    }
    let half = launched_under(20_000, 0, &fec(50));
    assert_eq!(half.bitrate_kbps, 8_988);
    let halves = Stream {
        launched: &half,
        ..stream
    };
    assert_eq!(
        decide(&request(9, 20_000, 0), &halves, &config(0)).bitrate_kbps,
        Some(8_988)
    );
    // Above 80 % the launch's share stops at 80 % (`fec_percentage` clamps
    // there instead of dropping error correction to zero), and a request
    // keeps that share whatever the setting says by now: 20 Mbps less 80 %,
    // 512 Kbps of audio and the overhead the remainder leaves room for.
    let clamped = launched_under(20_000, 0, &fec(90));
    assert_eq!(clamped.bitrate_kbps, 3_140);
    let clampeds = Stream {
        launched: &clamped,
        ..stream
    };
    assert_eq!(
        decide(&request(10, 20_000, 0), &clampeds, &fec(20)).bitrate_kbps,
        Some(3_140)
    );
}

/// Every answer names the stream's bitrate in the unit of its requests: the number the
/// client asked for last, else the one it launched with, however the encoder's share of it
/// is worked out. Android takes the bitrate of an answer to a rate alone as the stream's.
#[test]
fn answers_name_the_bitrate_in_the_unit_of_the_launch() {
    let launch = launched(20_000, 0);
    let changes = RateChanges::default();
    assert_eq!(changes.client_bitrate_kbps(14_988, &launch), 20_000);
    // The host's own controllers halved the encoder's bitrate: the number that gives the
    // encoder as much, so a client that asks for it again leaves the encoder where it is.
    assert_eq!(changes.client_bitrate_kbps(7_494, &launch), 10_633);
    for encoder in [
        1, 288, 500, 2_000, 7_494, 14_987, 14_988, 14_989, 100_000, 398_988,
    ] {
        let client = changes.client_bitrate_kbps(encoder, &launch);
        assert_eq!(
            crate::stream_policy::runtime_encoder_kbps(&launch, client, &config(0)),
            encoder,
            "{client} for {encoder}"
        );
        assert!(
            client == 1
                || crate::stream_policy::runtime_encoder_kbps(&launch, client - 1, &config(0))
                    < encoder,
            "{client} for {encoder} is the lowest"
        );
    }
    assert_eq!(changes.client_bitrate_kbps(9_000, stock()), 9_000);
    // A launch `max_bitrate` capped runs at the cap's bitrate, and says the cap: the
    // device's own 50 Mbps would stand in its stream menu for a stream at 20.
    let capped = launched_under(50_000, 0, &config(20_000));
    assert_eq!(capped.bitrate_kbps, 14_988);
    assert_eq!(changes.client_bitrate_kbps(14_988, &capped), 20_000);
    // PyroWave's share is a fixed amount.
    let wave = launched(100_000, 3);
    assert_eq!(
        changes.client_bitrate_kbps(wave.bitrate_kbps, &wave),
        100_000
    );
    assert_eq!(
        changes.client_bitrate_kbps(wave.bitrate_kbps - 10_000, &wave),
        90_000
    );

    let mut reconfigure = Reconfiguration::new(mode(1920, 1080, 60));
    let stream = Stream {
        launched: &launch,
        ..stream()
    };
    let raised = decide(&request(1, 30_000, 0), &stream, &config(0));
    changes.record(&raised, &mut reconfigure, Instant::now());
    let encoder = raised.bitrate_kbps.unwrap();
    assert_eq!(encoder, 22_988);
    assert_eq!(changes.client_bitrate_kbps(encoder, &launch), 30_000);
    // A rate alone, and a request the host cannot decide, answer with it.
    let stream = Stream {
        bitrate_kbps: changes.client_bitrate_kbps(encoder, &launch),
        ..stream
    };
    let rate = decide(&request(2, 0, 30), &stream, &config(0));
    assert_eq!(
        (rate.bitrate_kbps, rate.result.bitrate_kbps),
        (None, 30_000)
    );
    changes.record(&rate, &mut reconfigure, Instant::now());
    assert_eq!(changes.client_bitrate_kbps(encoder, &launch), 30_000);
    // Another route (the HTTP bitrate change) moved the encoder since.
    assert_eq!(changes.client_bitrate_kbps(11_494, &launch), 15_633);
    // On a stock launch the number asked for is the encoder's.
    let stock_changes = RateChanges::default();
    let own = decide(&request(3, 12_000, 0), &self::stream(), &config(0));
    stock_changes.record(&own, &mut reconfigure, Instant::now());
    assert_eq!(stock_changes.client_bitrate_kbps(12_000, stock()), 12_000);
}

/// The control loop reads `queued` to skip the lock; an answer recorded after
/// its look must still be taken on the next one.
#[test]
fn an_answer_recorded_after_the_loops_look_is_taken_on_the_next_one() {
    let changes = RateChanges::default();
    let mut reconfigure = Reconfiguration::new(mode(1920, 1080, 60));
    assert!(!changes.queued());
    assert_eq!(changes.take(), None);
    assert!(!changes.queued(), "a quiet pass reads the gate clear");
    // A bitrate alone queues its answer at once; the control loop may be
    // between passes when it is recorded.
    let raised = decide(&request(1, 30_000, 0), &stream(), &config(0));
    changes.record(&raised, &mut reconfigure, Instant::now());
    assert!(changes.queued(), "the next pass sees the answer");
    assert_eq!(changes.take(), Some(raised.result));
    assert_eq!(changes.take(), None);
    assert!(!changes.queued(), "the last answer cleared the gate");
    // What the session loop reports of a switch arms the gate even when it
    // holds no answer of its own; the next take clears it again.
    changes.taken(mode(1920, 1080, 30));
    assert!(changes.queued());
    assert_eq!(changes.take(), None);
    assert!(!changes.queued());
}

#[test]
fn rates_switch_up_to_the_ceiling_and_keep_the_size() {
    let up = decide(&request(1, 0, 120), &stream(), &config(0));
    assert_eq!(up.bitrate_kbps, None);
    assert_eq!(up.switch_to, Some(mode(1920, 1080, 120)));
    assert_eq!(up.result.fps, Outcome::APPLIED);
    assert_eq!(
        up.result.fps_millihz, 60_000,
        "the stream's rate until it switches"
    );
    assert_eq!(up.result.bitrate, Outcome::UNCHANGED);
    assert_eq!(up.result.bitrate_kbps, 20_000);
    let capped = decide(&request(2, 0, 240), &stream(), &config(0));
    assert_eq!(capped.switch_to, Some(mode(1920, 1080, 144)));
    assert_eq!(capped.result.fps, Outcome::clamped(Reason::EncoderLimit));
    let down = decide(&request(3, 0, 10), &stream(), &config(0));
    assert_eq!(down.switch_to, Some(mode(1920, 1080, 10)));
    // The size of a switch requested since, at the asked rate.
    let resizing = Stream {
        requested: mode(1280, 720, 60),
        ..stream()
    };
    let resized = decide(&request(4, 0, 90), &resizing, &config(0));
    assert_eq!(resized.switch_to, Some(mode(1280, 720, 90)));
    assert_eq!(resized.result.fps_millihz, 60_000);
    // Capped to the running rate.
    let at_ceiling = Stream {
        fps_ceiling_millihz: 60_000,
        ..stream()
    };
    let held = decide(&request(5, 30_000, 90), &at_ceiling, &config(0));
    assert_eq!(held.switch_to, Some(mode(1920, 1080, 60)));
    assert_eq!(held.bitrate_kbps, Some(30_000));
    assert_eq!(held.result.fps, Outcome::clamped(Reason::EncoderLimit));
    assert_eq!(held.result.bitrate, Outcome::APPLIED);
}

#[test]
fn a_stream_that_keeps_its_rate_still_takes_the_bitrate() {
    for (enabled, reason) in [(false, Reason::Disabled), (true, Reason::Codec)] {
        let fixed = Stream {
            fps_refusal: Some(refusal_reason(enabled)),
            ..stream()
        };
        let decision = decide(&request(9, 30_000, 120), &fixed, &config(0));
        assert_eq!(decision.switch_to, None);
        assert_eq!(decision.bitrate_kbps, Some(30_000));
        assert_eq!(decision.result.fps, Outcome::refused(reason));
        assert_eq!(decision.result.fps_millihz, 60_000);
        assert_eq!(decision.result.bitrate, Outcome::APPLIED);
    }
}

#[test]
fn invalid_requests_change_nothing_and_say_which_value_was_wrong() {
    let invalid = Outcome::refused(Reason::Invalid);
    for (request, bitrate, fps) in [
        (request(1, 0, 0), Outcome::UNCHANGED, invalid),
        (
            RateChangeRequest {
                serial: 2,
                bitrate_kbps: 30_000,
                fps_millihz: 9_999,
            },
            invalid,
            invalid,
        ),
        (
            RateChangeRequest {
                serial: 3,
                bitrate_kbps: 0,
                fps_millihz: MAX_FPS_MILLIHZ + 1,
            },
            Outcome::UNCHANGED,
            invalid,
        ),
    ] {
        let decision = decide(&request, &stream(), &config(0));
        assert_eq!(decision.bitrate_kbps, None);
        assert_eq!(decision.switch_to, None);
        assert_eq!(decision.result.serial, request.serial);
        assert_eq!(
            (decision.result.bitrate, decision.result.fps),
            (bitrate, fps)
        );
        assert_eq!(decision.result.bitrate_kbps, 20_000);
        assert_eq!(decision.result.fps_millihz, 60_000);
    }
}

#[test]
fn an_undecided_request_refuses_what_it_asked_for_and_is_still_answered() {
    let other = Outcome::refused(Reason::Other);
    for (request, bitrate, fps) in [
        (request(1, 30_000, 120), other, other),
        (request(2, 30_000, 0), other, Outcome::UNCHANGED),
        (request(3, 0, 120), Outcome::UNCHANGED, other),
    ] {
        let decision = refuse(&request, 20_000, 60_000, Reason::Other);
        assert_eq!(decision.bitrate_kbps, None);
        assert_eq!(decision.switch_to, None);
        assert_eq!(
            decision.result,
            RateChangeResult {
                serial: request.serial,
                bitrate_kbps: 20_000,
                fps_millihz: 60_000,
                bitrate,
                fps,
            }
        );
        let changes = RateChanges::default();
        let mut reconfigure = Reconfiguration::new(mode(1920, 1080, 60));
        changes.record(&decision, &mut reconfigure, Instant::now());
        assert_eq!(changes.take(), Some(decision.result));
        assert_eq!(reconfigure.requested(), mode(1920, 1080, 60));
    }
}

const SUPERSEDED: Outcome = Outcome::refused(Reason::Superseded);

/// The control thread and the session loop around one stream at 1080p60.
struct Session {
    now: Instant,
    reconfigure: Reconfiguration,
    changes: RateChanges,
}

impl Session {
    fn new() -> Self {
        Self {
            now: Instant::now(),
            reconfigure: Reconfiguration::new(mode(1920, 1080, 60)),
            changes: RateChanges::default(),
        }
    }

    fn ask(&mut self, serial: u32, bitrate_kbps: u32, fps: u32) {
        let stream = Stream {
            fps_millihz: self.reconfigure.current().fps_millihz,
            requested: self.reconfigure.requested(),
            ..stream()
        };
        let decision = decide(&request(serial, bitrate_kbps, fps), &stream, &config(0));
        self.changes
            .record(&decision, &mut self.reconfigure, self.now);
    }

    fn reconfigure(&mut self, mode: Mode) {
        let outcome = self.reconfigure.on_request(self.now, mode);
        self.changes.on_reconfigure(outcome);
    }

    /// The session loop's next switch, once due.
    fn take(&mut self) -> Option<Mode> {
        self.now += Reconfiguration::MIN_INTERVAL;
        let to = self.reconfigure.take_due(self.now)?;
        self.changes.taken(to);
        Some(to)
    }

    fn ran(&mut self, mode: Mode) {
        self.changes.switched(mode, None);
    }

    fn went_back(&mut self, from: Mode, reason: Reason) {
        self.reconfigure.refused(from, from);
        self.changes.switched(from, Some(reason));
    }

    fn answers(&mut self) -> Vec<(u32, u32, Outcome)> {
        std::iter::from_fn(|| self.changes.take())
            .map(|result| (result.serial, result.fps_millihz, result.fps))
            .collect()
    }
}

#[test]
fn a_rate_is_answered_once_the_encoder_runs_at_it() {
    let mut session = Session::new();
    session.ask(1, 30_000, 120);
    assert!(session.answers().is_empty(), "the switch has not run");
    assert_eq!(session.take(), Some(mode(1920, 1080, 120)));
    assert!(session.answers().is_empty());
    session.ran(mode(1920, 1080, 120));
    assert_eq!(session.answers(), [(1, 120_000, Outcome::APPLIED)]);
    // Bitrate-only and running-rate requests are answered at once.
    session.ask(2, 25_000, 0);
    session.ask(3, 0, 120);
    assert_eq!(
        session.answers(),
        [
            (2, 120_000, Outcome::UNCHANGED),
            (3, 120_000, Outcome::APPLIED)
        ]
    );
    assert_eq!(session.take(), None);
}

#[test]
fn a_later_bitrate_is_answered_before_a_rate_with_the_bitrate_set_then() {
    // The order clients see: a rate's answer waits for its switch and keeps the bitrate
    // decided with it, so they take a bitrate only from the newest serial
    // (rubylight_protocol::rate_change).
    let mut session = Session::new();
    session.ask(1, 30_000, 120);
    session.ask(2, 40_000, 0);
    let bitrates = |session: &mut Session| -> Vec<(u32, u32, Outcome)> {
        std::iter::from_fn(|| session.changes.take())
            .map(|result| (result.serial, result.bitrate_kbps, result.bitrate))
            .collect()
    };
    assert_eq!(bitrates(&mut session), [(2, 40_000, Outcome::APPLIED)]);
    session.take().unwrap();
    session.ran(mode(1920, 1080, 120));
    assert_eq!(bitrates(&mut session), [(1, 30_000, Outcome::APPLIED)]);
}

#[test]
fn a_switch_the_encoder_cannot_make_is_refused_with_the_rate_kept() {
    let mut session = Session::new();
    session.ask(1, 0, 120);
    session.take().unwrap();
    session.went_back(mode(1920, 1080, 60), Reason::EncoderFailed);
    assert_eq!(
        session.answers(),
        [(1, 60_000, Outcome::refused(Reason::EncoderFailed))]
    );
    // The session loop's own refusal (the setting changed since) answers the same way.
    session.ask(2, 0, 90);
    session.take().unwrap();
    session.went_back(mode(1920, 1080, 60), Reason::Disabled);
    assert_eq!(
        session.answers(),
        [(2, 60_000, Outcome::refused(Reason::Disabled))]
    );
    assert_eq!(session.reconfigure.current(), mode(1920, 1080, 60));
}

#[test]
fn later_requests_supersede_a_queued_rate() {
    let mut session = Session::new();
    session.ask(1, 0, 120);
    // A bitrate alone, or an invalid rate, leaves the queued rate alone.
    session.ask(2, 30_000, 0);
    session.ask(3, 0, 5);
    assert_eq!(
        session.answers(),
        [
            (2, 60_000, Outcome::UNCHANGED),
            (3, 60_000, Outcome::refused(Reason::Invalid))
        ]
    );
    // Another rate replaces it.
    session.ask(4, 0, 90);
    assert_eq!(session.answers(), [(1, 60_000, SUPERSEDED)]);
    // The queued rate again: this request waits for the switch, which keeps its wait.
    session.ask(5, 0, 90);
    assert_eq!(session.answers(), [(4, 60_000, SUPERSEDED)]);
    assert_eq!(session.take(), Some(mode(1920, 1080, 90)));
    session.ran(mode(1920, 1080, 90));
    assert_eq!(session.answers(), [(5, 90_000, Outcome::APPLIED)]);
    // Back to the running rate before the switch: nothing switches.
    session.ask(6, 0, 30);
    session.ask(7, 0, 90);
    assert_eq!(
        session.answers(),
        [(6, 90_000, SUPERSEDED), (7, 90_000, Outcome::APPLIED)]
    );
    assert_eq!(session.take(), None);
}

#[test]
fn reconfigures_keep_a_queued_rate_only_at_its_rate() {
    let mut session = Session::new();
    session.ask(1, 0, 90);
    // Another size at the queued rate keeps it, and the switch takes both.
    session.reconfigure(mode(1280, 720, 90));
    assert!(session.answers().is_empty());
    assert_eq!(session.take(), Some(mode(1280, 720, 90)));
    session.ran(mode(1280, 720, 90));
    assert_eq!(session.answers(), [(1, 90_000, Outcome::APPLIED)]);
    // A size asked for before keeps its size.
    session.reconfigure(mode(1920, 1080, 90));
    session.ask(2, 0, 120);
    assert_eq!(session.take(), Some(mode(1920, 1080, 120)));
    session.ran(mode(1920, 1080, 120));
    assert_eq!(session.answers(), [(2, 120_000, Outcome::APPLIED)]);
    // Another rate, or the current mode, replaces it.
    session.ask(3, 0, 60);
    session.reconfigure(mode(1280, 720, 30));
    assert_eq!(session.answers(), [(3, 120_000, SUPERSEDED)]);
    session.ask(4, 0, 60);
    session.reconfigure(mode(1920, 1080, 120));
    assert_eq!(session.answers(), [(4, 120_000, SUPERSEDED)]);
    assert_eq!(session.take(), None);
    // An invalid 0x5532 payload changes nothing.
    session.ask(5, 0, 60);
    session
        .changes
        .on_reconfigure(reconfigure::Outcome::Invalid);
    assert!(session.answers().is_empty());
}

#[test]
fn a_switch_still_running_when_the_next_is_taken_is_superseded() {
    let mut session = Session::new();
    session.ask(1, 0, 90);
    session.take().unwrap();
    session.ask(2, 0, 120);
    session.take().unwrap();
    session.ran(mode(1920, 1080, 120));
    assert_eq!(
        session.answers(),
        [(1, 60_000, SUPERSEDED), (2, 120_000, Outcome::APPLIED)]
    );
}

#[test]
fn a_queued_rate_for_the_mode_a_failed_switch_went_back_to_is_running() {
    let mut session = Session::new();
    session.ask(1, 0, 120);
    session.take().unwrap();
    // Asked back for 60 while the switch to 120 runs: queued against the switching mode.
    session.ask(2, 0, 60);
    assert!(session.answers().is_empty());
    session.went_back(mode(1920, 1080, 60), Reason::EncoderFailed);
    assert_eq!(
        session.answers(),
        [
            (1, 60_000, Outcome::refused(Reason::EncoderFailed)),
            (2, 60_000, Outcome::APPLIED)
        ]
    );
    assert_eq!(session.take(), None);
}
