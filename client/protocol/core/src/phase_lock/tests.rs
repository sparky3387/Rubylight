use super::*;
use alloc::vec::Vec;

const PERIOD: i64 = 8_333_333; // 120.00 Hz on the client.

#[test]
fn report_round_trips_and_rejects_nonsense() {
    let report = Report {
        frames: 60,
        period_ns: PERIOD as u32,
        lead_ns: -1_200_000,
        spread_ns: 900_000,
    };
    let bytes = report.encode();
    assert_eq!(Report::decode(&bytes), Some(report));

    let mut longer = bytes.to_vec();
    longer.extend_from_slice(&[0xff; 8]);
    assert_eq!(
        Report::decode(&longer),
        Some(report),
        "newer clients may append fields"
    );

    assert_eq!(Report::decode(&bytes[..REPORT_BYTES - 1]), None);
    let mut version = bytes;
    version[0] = 2;
    assert_eq!(Report::decode(&version), None);
    let zero_period = Report {
        period_ns: 0,
        ..report
    }
    .encode();
    assert_eq!(Report::decode(&zero_period), None);
    let wild_lead = Report {
        lead_ns: 2 * PERIOD as i32,
        ..report
    }
    .encode();
    assert_eq!(Report::decode(&wild_lead), None);
    let no_frames = Report {
        frames: 0,
        ..report
    }
    .encode();
    assert_eq!(Report::decode(&no_frames), None);
}

#[test]
fn window_reports_the_early_edge() {
    let mut window = SlackWindow::default();
    for i in 0..100 {
        window.push(3_000_000 + i * 10_000, PERIOD); // 3.00 to 3.99 ms
    }
    let report = window.report(10).unwrap();
    assert_eq!(report.frames, 100);
    assert_eq!(report.period_ns, PERIOD as u32);
    assert!((report.lead_ns - 3_100_000).abs() <= 20_000, "{report:?}");
    assert!(
        (report.spread_ns as i64 - 800_000).abs() <= 20_000,
        "{report:?}"
    );
    assert!(window.is_empty());
    assert_eq!(
        window.report(1),
        None,
        "the window starts over after a report"
    );
}

#[test]
fn a_cluster_straddling_the_latch_reads_as_slightly_late() {
    // Half the frames make the latch with 0.2 ms to spare, half miss it by 0.2 ms and so
    // have almost a full refresh of slack until the next one.
    let mut window = SlackWindow::default();
    for i in 0..50 {
        window.push(200_000 + i, PERIOD);
        window.push(PERIOD - 200_000 - i, PERIOD);
    }
    let report = window.report(10).unwrap();
    assert!(
        report.lead_ns < 0 && report.lead_ns > -300_000,
        "{report:?}"
    );
    assert!(report.spread_ns < 500_000, "{report:?}");
}

#[test]
fn a_refresh_rate_change_restarts_the_window() {
    let mut window = SlackWindow::default();
    window.push(1_000_000, PERIOD);
    window.push(1_000_000, 16_666_667);
    assert_eq!(window.len(), 1);
    assert_eq!(window.report(1).unwrap().period_ns, 16_666_667);
}

#[test]
fn the_lock_waits_for_a_report() {
    let mut lock = PhaseLock::default();
    assert!(!lock.locked());
    assert_eq!(lock.next_interval_ns(8_331_945), 8_331_945);
}

/// Deterministic xorshift for jitter.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// Uniform in [-amplitude, amplitude].
    fn jitter(&mut self, amplitude: i64) -> i64 {
        if amplitude == 0 {
            0
        } else {
            (self.next() % (2 * amplitude as u64 + 1)) as i64 - amplitude
        }
    }
}

struct Outcome {
    /// Slack of every frame after the lock settled, in client nanoseconds.
    settled: Vec<i64>,
}

/// Simulates a host at 120.02 Hz streaming to a 120.00 Hz client for `seconds`.
///
/// `ppm` is how much faster the host's clock runs than the client's. Frames reach the client
/// `latency_ns` (plus uniform jitter) after capture; the client reports every 60 frames and the
/// report reaches the host 5 frames later. Slack is measured against latch deadlines at
/// `latch_phase_ns + n * PERIOD`.
fn simulate(
    lock_enabled: bool,
    ppm: i64,
    jitter_ns: i64,
    seconds: i64,
    latch_phase_ns: i64,
) -> Outcome {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut lock = PhaseLock::default();
    let mut window = SlackWindow::default();
    let host_nominal = 1_000_000_000 / 120; // The host's own idea of 120 Hz.
    let latency_ns = 14_000_000;
    let mut host_time: i64 = 0;
    let mut in_flight: Vec<(usize, Report)> = Vec::new();
    let frames = (seconds * 120) as usize;
    let mut settled = Vec::new();
    for frame in 0..frames {
        // Host time to client time.
        let capture = host_time + host_time * ppm / 1_000_000;
        let ready = capture + latency_ns + rng.jitter(jitter_ns);
        let slack = (latch_phase_ns - ready).rem_euclid(PERIOD);
        if frame >= 120 * 20 {
            settled.push(slack);
        }
        window.push(slack, PERIOD);
        if window.len() == 60 {
            in_flight.push((frame + 5, window.report(30).unwrap()));
        }
        while let Some(&(due, report)) = in_flight.first() {
            if due > frame {
                break;
            }
            in_flight.remove(0);
            if lock_enabled {
                lock.on_report(&report);
            }
        }
        host_time += lock.next_interval_ns(host_nominal);
    }
    Outcome { settled }
}

fn percentile(values: &mut [i64], p: usize) -> i64 {
    values.sort_unstable();
    values[(values.len() - 1) * p / 100]
}

fn mean(values: &[i64]) -> i64 {
    values.iter().sum::<i64>() / values.len() as i64
}

#[test]
fn without_the_lock_the_wait_drifts_across_a_whole_refresh() {
    // 167 ppm: one full refresh of drift every ~50 s.
    let mut outcome = simulate(false, 167, 300_000, 120, 3_000_000);
    let low = percentile(&mut outcome.settled, 1);
    let high = percentile(&mut outcome.settled, 99);
    assert!(
        high - low > PERIOD * 9 / 10,
        "drift should sweep the whole refresh: {low}..{high}"
    );
}

#[test]
fn the_lock_holds_frames_just_before_the_latch_despite_drift() {
    for (ppm, jitter, phase) in [
        (167, 300_000, 3_000_000),
        (-167, 300_000, 7_000_000),
        (500, 1_000_000, 0),
        (0, 0, 4_100_000),
    ] {
        let mut outcome = simulate(true, ppm, jitter, 600, phase);
        let average = mean(&outcome.settled);
        let low = percentile(&mut outcome.settled, 1);
        let high = percentile(&mut outcome.settled, 99);
        // Locked: nearly every frame makes its latch with some room, and the average wait is
        // the margin plus jitter rather than half a refresh (4.2 ms) that swings over time.
        assert!(
            low > 0 && high < PERIOD / 2,
            "ppm {ppm} jitter {jitter}: slack {low}..{high}"
        );
        assert!(
            average < PhaseLock::DEFAULT_MARGIN_NS + 2 * jitter + 500_000,
            "ppm {ppm} jitter {jitter}: average slack {average}"
        );
    }
}

#[test]
fn interval_changes_stay_small() {
    let mut lock = PhaseLock::default();
    lock.on_report(&Report {
        frames: 60,
        period_ns: PERIOD as u32,
        lead_ns: 4_000_000,
        spread_ns: 0,
    });
    let nominal = 1_000_000_000 / 120;
    for _ in 0..120 {
        let interval = lock.next_interval_ns(nominal);
        assert!(
            (interval - PERIOD).abs() <= PhaseLock::MAX_STEP_NS + PERIOD / 100,
            "{interval}"
        );
    }
}

/// A 60 fps stream locked to a 60 Hz screen, with a heavy tail of late frames (decode and
/// Wi-Fi): an exponential delay of `tail_ns` on average on top of a fixed latency. Reports go
/// out every 30 frames with their elapsed time when `paced`, plain otherwise. Returns the share
/// of settled frames that missed their latch, in tenths of a percent, and their average slack.
fn sixty_on_sixty(paced: bool, tail_ns: f64) -> (usize, i64) {
    const SIXTY: i64 = 16_666_667;
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut lock = PhaseLock::default();
    let mut window = SlackWindow::default();
    let mut host_time: i64 = 0;
    let mut in_flight: Vec<(usize, Report)> = Vec::new();
    let (mut missed, mut settled, mut slack_sum) = (0usize, 0usize, 0i64);
    for frame in 0..60 * 300 {
        let capture = host_time + host_time * 50 / 1_000_000;
        let uniform = (rng.next() >> 11) as f64 / (1u64 << 53) as f64;
        let tail = (-(1.0 - uniform).ln() * tail_ns) as i64;
        let ready = capture + 20_000_000 + tail;
        let slack = (5_000_000 - ready).rem_euclid(SIXTY);
        // The latch this capture is aimed at is the one its frame makes without delay.
        let aimed = (5_000_000 - capture - 20_000_000).rem_euclid(SIXTY);
        if frame >= 60 * 30 {
            settled += 1;
            if tail > aimed {
                missed += 1;
            }
            slack_sum += slack;
        }
        window.push(slack, SIXTY);
        if window.len() == 30 {
            let report = if paced {
                window.report_over(10, 30 * SIXTY)
            } else {
                window.report(10)
            };
            in_flight.push((frame + 3, report.unwrap()));
        }
        while let Some(&(due, report)) = in_flight.first() {
            if due > frame {
                break;
            }
            in_flight.remove(0);
            lock.on_report(&report);
        }
        host_time += lock.next_interval_ns(SIXTY);
    }
    (missed * 1000 / settled, slack_sum / settled as i64)
}

#[test]
fn at_one_frame_per_refresh_fewer_frames_miss_their_latch() {
    // Retroid Pocket Flip 2 (60 Hz) against a 120 Hz phone: at 60 fps a frame that misses
    // its latch costs a whole refresh and the next frame's slot.
    for (tail, plain_max, paced_max) in [
        (1_000_000.0, 25, 13),
        (2_000_000.0, 50, 30),
        (3_000_000.0, 70, 60),
    ] {
        let (plain, plain_wait) = sixty_on_sixty(false, tail);
        let (paced, paced_wait) = sixty_on_sixty(true, tail);
        assert!(
            plain <= plain_max && paced <= paced_max,
            "tail {tail}: {plain}\u{2030} missed plain, {paced}\u{2030} paced"
        );
        // The extra room costs well under a millisecond of wait, misses included.
        assert!(
            paced_wait - plain_wait < 1_000_000,
            "tail {tail}: {plain_wait} -> {paced_wait} ns"
        );
    }
}

#[test]
fn the_extra_room_needs_a_frame_for_nearly_every_refresh() {
    let fill = |window: &mut SlackWindow, period: i64| {
        for i in 0..30 {
            window.push(2_000_000 + (i % 10) * 400_000, period);
        }
    };
    let mut window = SlackWindow::default();
    fill(&mut window, 16_666_667);
    let plain = window.report(10).unwrap();
    // 30 frames in half a second on a 60 Hz screen: one per refresh.
    fill(&mut window, 16_666_667);
    let paced = window.report_over(10, 500_000_000).unwrap();
    assert_eq!(paced.lead_ns, plain.lead_ns - plain.spread_ns as i32 / 4);
    assert_eq!(
        (paced.frames, paced.spread_ns, paced.period_ns),
        (plain.frames, plain.spread_ns, plain.period_ns)
    );
    // The same frames on a 120 Hz screen are one per two refreshes: a miss costs no frame.
    fill(&mut window, 8_333_333);
    let half = window.report_over(10, 500_000_000).unwrap();
    fill(&mut window, 8_333_333);
    assert_eq!(half, window.report(10).unwrap());
    // Unknown elapsed time: the plain report.
    fill(&mut window, 16_666_667);
    assert_eq!(window.report_over(10, 0).unwrap(), plain);
}

const SIXTY: i64 = 16_666_667; // 60.00 Hz on the client.
const DESKTOP: i64 = 4_166_667; // A new picture every refresh of a 240 Hz desktop.
const GAME: i64 = 8_333_333; // A game at 120 fps.

/// A frame the host sent in a [`retroid`] run: when it claimed the frame, how old its picture
/// was by then, and the frame's slack at the client, all in client nanoseconds, and the latch
/// that shows it.
struct Sent {
    at_ns: i64,
    age_ns: i64,
    slack_ns: i64,
    latch: i64,
}

/// A 60 fps stream to a 60.000 Hz screen (Retroid Pocket Flip 2) from a host whose clock runs
/// `ppm` fast, for `seconds`, of content with a new picture every `content_ns`. The host claims
/// frames like its arrival pacer: once 7/8 of a frame of credit has built up at the locked
/// interval, at least 3/4 of an interval after the last claim, with at most 1.5 frames banked
/// and a quarter frame more lent from a grace that refills at a tenth a second. It then waits
/// for the next picture when that comes within a quarter interval and 0.5 ms, and takes the
/// newest one, aged, otherwise. The lock gets the step the host's `PhaseSync` passes: a
/// picture, for a whole 2 or 3 of them per frame. In the seconds of `busy` each claim comes a
/// further 5 to 15 ms late, like a host busy with a build, and takes the newest picture then.
/// Frames are ready 20 ms plus up to 3 ms after the claim; the client reports every half
/// second with its elapsed time, and a report reaches the host 3 frames later.
fn retroid(
    lock: &mut PhaseLock,
    ppm: i64,
    content_ns: i64,
    busy: core::ops::Range<i64>,
    seconds: i64,
    seed: u64,
) -> Vec<Sent> {
    let mut rng = Rng(seed);
    let mut window = SlackWindow::default();
    let mut in_flight: Vec<(usize, Report)> = Vec::new();
    let (mut credit, mut credit_at, mut last_claim) = (1.5f64, 0i64, i64::MIN / 2);
    let (mut grace, mut grace_at) = (0.25f64, 0i64);
    let pictures = (SIXTY + content_ns / 2) / content_ns;
    let step = if (2..=3).contains(&pictures) {
        SIXTY / pictures
    } else {
        0
    };
    let mut last_report: Option<i64> = None;
    let mut sent = Vec::new();
    loop {
        lock.set_step(step);
        let interval = lock.next_interval_ns(SIXTY);
        let spaced = (last_claim + interval * 3 / 4).max(0);
        grace = (grace + (spaced - grace_at) as f64 * 0.1 / 1e9).min(0.25);
        grace_at = spaced;
        let banked = (credit + (spaced - credit_at) as f64 / interval as f64).min(1.5);
        if banked < 0.875 && grace > 0.0 {
            let lent = (0.875 - banked).min(grace);
            (grace, credit, credit_at) = (grace - lent, banked + lent, spaced);
        }
        let funded = credit_at + ((0.875 - credit).max(0.0) * interval as f64) as i64;
        let allowed = funded.max(spaced);
        let newest = allowed.div_euclid(content_ns) * content_ns;
        let mut claim =
            if newest < allowed && newest + content_ns - allowed <= interval / 4 + 500_000 {
                newest + content_ns
            } else {
                allowed
            };
        if claim >= seconds * 1_000_000_000 {
            return sent;
        }
        if busy.contains(&(claim / 1_000_000_000)) {
            claim += 5_000_000 + (rng.next() % 10_000_001) as i64;
        }
        credit = ((credit + (claim - credit_at) as f64 / interval as f64).min(1.5) - 1.0).max(-1.0);
        credit_at = claim;
        last_claim = claim;
        let at_ns = claim + claim * ppm / 1_000_000;
        let age_ns = claim - claim.div_euclid(content_ns) * content_ns;
        let ready = at_ns + 20_000_000 + (rng.next() % 3_000_001) as i64;
        let slack_ns = (5_000_000 - ready).rem_euclid(SIXTY);
        sent.push(Sent {
            at_ns,
            age_ns,
            slack_ns,
            latch: (ready + slack_ns) / SIXTY,
        });
        window.push(slack_ns, SIXTY);
        let since = *last_report.get_or_insert(ready);
        if ready - since >= 500_000_000 {
            last_report = Some(ready);
            if let Some(report) = window.report_over(10, ready - since) {
                in_flight.push((sent.len() + 3, report));
            }
        }
        while let Some(&(due, report)) = in_flight.first() {
            if due > sent.len() {
                break;
            }
            in_flight.remove(0);
            lock.on_report(&report);
        }
    }
}

/// The frames sent in `seconds` of client time: their mean interval and their pictures' median
/// and 90th percentile wait, from the picture to the latch that shows it less the fixed 20 ms
/// of the pipeline: an aged picture waits at the host what it saves at the client.
fn settled(sent: &[Sent], seconds: core::ops::Range<i64>) -> (i64, i64, i64) {
    let range = seconds.start * 1_000_000_000..seconds.end * 1_000_000_000;
    let frames: Vec<&Sent> = sent
        .iter()
        .filter(|frame| range.contains(&frame.at_ns))
        .collect();
    let interval = (frames[frames.len() - 1].at_ns - frames[0].at_ns) / (frames.len() as i64 - 1);
    let mut wait: Vec<i64> = frames
        .iter()
        .map(|frame| frame.age_ns + frame.slack_ns)
        .collect();
    (
        interval,
        percentile(&mut wait, 50),
        percentile(&mut wait, 90),
    )
}

/// Frames sent in `seconds` of client time that reach the same latch as the frame before: one
/// of the two is never shown.
fn dropped(sent: &[Sent], seconds: core::ops::Range<i64>) -> usize {
    let range = seconds.start * 1_000_000_000..seconds.end * 1_000_000_000;
    let latches: Vec<i64> = sent
        .iter()
        .filter(|frame| range.contains(&frame.at_ns))
        .map(|frame| frame.latch)
        .collect();
    latches.windows(2).filter(|pair| pair[1] <= pair[0]).count()
}

#[test]
fn the_lock_recovers_after_the_host_was_busy() {
    // 20 s of late claims (a build on the host PC) sweep the frames around the client's refresh.
    // The trim used to run to its limit meanwhile and stay there once the host was free: it
    // sent at 60.5 to 61 fps, and frames waited 8 to 11 ms for their latch instead of about 4.
    recovers_after_the_host_was_busy(&[100, 4_000]);
}

#[test]
fn the_lock_recovers_after_the_host_was_busy_with_a_slow_clock() {
    // Frames that need a trim of 55 us a frame, like a real pair at 16.72 ms against 16.667
    // (the pacer's grace adds about 28 us here), and more. From far out the phase correction
    // trailed such frames by over half a refresh, where they read late, and the trim ran off
    // the wrong way: 15 s later they had not locked again, at an interval 0.1 to 0.2 ms short.
    recovers_after_the_host_was_busy(&[-1_650, -3_300, -4_000]);
}

fn recovers_after_the_host_was_busy(ppms: &[i64]) {
    for &ppm in ppms {
        for seed in 1..=3 {
            let mut lock = PhaseLock::default();
            let sent = retroid(&mut lock, ppm, DESKTOP, 10..30, 45, seed);
            // Five seconds after the host is free again: the screen's rate, frames just in time.
            let (interval, median, _) = settled(&sent, 35..45);
            assert!(
                (interval - SIXTY).abs() < 20_000,
                "ppm {ppm} seed {seed}: interval {interval}"
            );
            assert!(
                median < 6_500_000,
                "ppm {ppm} seed {seed}: median slack {median}"
            );
        }
    }
}

#[test]
fn the_lock_recovers_from_a_trim_at_its_limit() {
    // The state the field runs stayed in: the trim at a hundredth of a refresh per frame. Within
    // seven seconds it is back, following the drift measured from report to report.
    for (ppm, trim) in [
        (100, -SIXTY / 100),
        (100, SIXTY / 100),
        (4_000, -SIXTY / 100),
        (-4_000, SIXTY / 100),
    ] {
        for seed in 1..=3 {
            let mut lock = PhaseLock::default();
            lock.on_report(&Report {
                frames: 30,
                period_ns: SIXTY as u32,
                lead_ns: 0,
                spread_ns: 0,
            });
            (lock.pending_ns, lock.trim_ns) = (0, trim);
            let sent = retroid(&mut lock, ppm, DESKTOP, 0..0, 20, seed);
            let (interval, median, _) = settled(&sent, 7..20);
            assert!(
                (interval - SIXTY).abs() < 20_000,
                "ppm {ppm} trim {trim} seed {seed}: interval {interval}"
            );
            assert!(
                median < 6_500_000,
                "ppm {ppm} trim {trim} seed {seed}: median slack {median}"
            );
        }
    }
}

#[test]
fn a_jump_past_half_a_refresh_leaves_the_trim_alone() {
    let report = |error: i64| Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: (PhaseLock::DEFAULT_MARGIN_NS + error) as i32,
        spread_ns: 0,
    };
    let mut lock = PhaseLock::default();
    lock.on_report(&report(0));
    // Errors within half a refresh (8.33 ms) of the last one build the trim as always.
    let mut trim = 0;
    for error in [3_000_000, -5_000_000, 3_300_000, -4_000_000] {
        lock.on_report(&report(error));
        trim += error / 30 / 16;
        assert_eq!(lock.trim_ns, trim, "error {error}");
    }
    // Further means the frames went around the refresh, or one window was off: the trim stays,
    // while the phase correction still applies.
    lock.on_report(&report(4_400_000));
    assert_eq!((lock.trim_ns, lock.pending_ns), (trim, 2_200_000));
    // However far out: starting it over threw away the trim a slow client clock needs, and the
    // measured drift brings back one that ran off.
    let far = -SIXTY / 200 - 1;
    lock.trim_ns = far;
    lock.on_report(&report(-4_000_000));
    assert_eq!((lock.trim_ns, lock.pending_ns), (far, -2_000_000));
    lock.on_report(&report(-3_000_000));
    assert_eq!(lock.trim_ns, far - 3_000_000 / 30 / 16);
}

#[test]
fn a_game_at_twice_the_stream_rate_keeps_its_frames_before_the_latch() {
    // At 60 fps the host takes every second picture of a 120 fps game and can only move frames
    // a picture later, never earlier. Chasing the margin from below, the lock ran its trim to
    // the limit in every session while frames waited 13 to 15 ms, most of them a whole refresh
    // after missing their latch. Now frames drift through less than a picture past the margin,
    // later with the host's clock fast and earlier with it slow, also at 55 us a frame (-1650
    // here, a real pair) and more: calm, and once a busy host is free again. Over 45 s the wait
    // depends on where in that picture frames happen to be.
    for ppm in [100, -100, 1_000, -1_000, -1_650, -3_300] {
        for seed in 1..=3 {
            for (busy, after) in [(0..0, 5..45), (10..30, 35..45)] {
                let mut lock = PhaseLock::default();
                let sent = retroid(&mut lock, ppm, GAME, busy.clone(), 45, seed);
                let (interval, median, p90) = settled(&sent, after.clone());
                let case = alloc::format!("ppm {ppm} seed {seed} busy {busy:?}");
                assert_eq!(lock.trim_ns, 0, "{case}");
                assert!(interval > SIXTY - 20_000, "{case}: interval {interval}");
                assert!(median < 10_000_000, "{case}: median wait {median}");
                assert!(p90 < 12_500_000, "{case}: 90th percentile wait {p90}");
                assert_eq!(dropped(&sent, after), 0, "{case}");
            }
        }
    }
}

#[test]
fn a_game_at_twice_the_stream_rate_waits_about_half_a_picture_past_the_margin() {
    // Over 400 s frames go through every place within a picture past the margin, which costs
    // half a picture on average on top of it, plus the margin's own share of the spread and of
    // the frames' jitter: about 7.5 ms here, the earliest place a frame can hold. Before, frames
    // drifting earlier moved a picture later up to a report after it was due, and spread the
    // move over half a second: 9.9 and 11.3 ms at -1650 and -3300 ppm. Frames drifting later
    // waited less (6.5 and 5.4 ms at 100 and 1000 ppm) because the lock let them under the
    // margin, where 10 and 89 of them shared a latch with the frame before.
    for ppm in [100, -100, 1_000, -1_000, -1_650, -3_300] {
        let mut lock = PhaseLock::default();
        let sent = retroid(&mut lock, ppm, GAME, 0..0, 400, 1);
        let (_, median, p90) = settled(&sent, 50..400);
        let half = PhaseLock::DEFAULT_MARGIN_NS + GAME / 2;
        assert!(median < half + 3_000_000, "ppm {ppm}: median wait {median}");
        assert!(
            p90 < half + 6_500_000,
            "ppm {ppm}: 90th percentile wait {p90}"
        );
        assert_eq!(dropped(&sent, 50..400), 0, "ppm {ppm}");
    }
}

#[test]
fn a_picture_move_lands_at_the_frame_it_is_due() {
    let report = |lead_ns: i64| Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: lead_ns as i32,
        spread_ns: 0,
    };
    // Frames 100 us earlier every frame show their early edge 1.5 ms short of where it is now:
    // at 8 ms (9.5 ms now) it reaches a picture and a quarter margin past the 1.5 ms margin
    // (10.21 ms) in 8 frames. Frames 100 us later every frame: from 3.5 ms (2 ms now) they drop
    // under the margin in 6.
    for (drift, lead, due) in [(100_000, 8_000_000, 8), (-100_000, 3_500_000, 6)] {
        let mut lock = PhaseLock::default();
        lock.set_step(GAME);
        lock.on_report(&report(5_000_000));
        lock.drift_ns = Some(drift);
        lock.on_report(&report(lead));
        for frame in 0..due {
            assert_eq!(
                lock.next_interval_ns(SIXTY),
                SIXTY,
                "drift {drift} frame {frame}"
            );
        }
        assert_eq!(lock.next_interval_ns(SIXTY), SIXTY + GAME, "drift {drift}");
        assert_eq!(lock.next_interval_ns(SIXTY), SIXTY, "drift {drift}");
    }
    // Due past half a window: the next report decides.
    let mut lock = PhaseLock::default();
    lock.set_step(GAME);
    lock.on_report(&report(5_000_000));
    lock.drift_ns = Some(100_000);
    lock.on_report(&report(5_000_000));
    assert_eq!((lock.pending_ns, lock.hold_frames), (0, 0));
}

#[test]
fn frames_that_only_move_later_stay_less_than_a_picture_past_the_margin() {
    let report = |lead_ns: i64, spread_ns: u32| Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: lead_ns as i32,
        spread_ns,
    };
    let mut lock = PhaseLock::default();
    // A 240 Hz desktop at 60 fps: the host takes an earlier picture as readily as a later one.
    lock.set_step(0);
    lock.on_report(&report(0, 0));
    assert_eq!(lock.pending_ns, -750_000);
    // A 120 fps game: frames from the 1.5 ms margin to a picture and a quarter margin past it
    // stay where they are, counted round the refresh: 9 ms early reads as 7.7 ms late.
    lock.set_step(GAME);
    for lead in [
        1_500_000,
        5_000_000,
        8_333_333,
        9_000_000 - SIXTY,
        10_200_000 - SIXTY,
    ] {
        lock.on_report(&report(lead, 0));
        assert_eq!((lock.pending_ns, lock.trim_ns), (0, 0), "lead {lead}");
    }
    // Anywhere else they move later: under the margin (on to the next latch), further past it,
    // and late ones round to the next latch.
    for lead in [1_490_000, -3_000_000, 10_220_000 - SIXTY] {
        lock.on_report(&report(5_000_000, 0));
        lock.on_report(&report(lead, 0));
        assert_eq!((lock.pending_ns, lock.trim_ns), (GAME, 0), "lead {lead}");
    }
    // The move applies at once, and a window across it reads as a wide spread: the lock waits
    // for one that shows where the frames went.
    assert_eq!(lock.next_interval_ns(SIXTY), SIXTY + GAME);
    lock.on_report(&report(-3_000_000, 5_000_000));
    assert_eq!(lock.pending_ns, 0);
    for _ in 0..45 {
        assert_eq!(lock.next_interval_ns(SIXTY), SIXTY);
    }
    // A window scattered over more than half a refresh stays suppressed even after recent_move expires.
    lock.on_report(&report(-3_000_000, 9_000_000));
    assert_eq!(lock.pending_ns, 0);
    // A moderately wide window (between a quarter and half a refresh) moves once recent_move expires.
    lock.on_report(&report(-3_000_000, 5_000_000));
    assert_eq!(lock.pending_ns, GAME);
    // A 180 fps game moves two pictures at once when the frames have room for both.
    let mut lock = PhaseLock::default();
    lock.set_step(SIXTY / 3);
    lock.on_report(&report(-3_000_000, 0));
    assert_eq!(lock.pending_ns, SIXTY / 3 * 2);
    // 60 fps of a 120 fps game on a 120 Hz screen: every picture lands on the same phase.
    let mut lock = PhaseLock::default();
    lock.set_step(GAME);
    for lead in [-3_000_000, 0, 3_000_000] {
        lock.on_report(&Report {
            frames: 30,
            period_ns: GAME as u32,
            lead_ns: lead,
            spread_ns: 0,
        });
        assert_eq!((lock.pending_ns, lock.trim_ns), (0, 0), "lead {lead}");
    }
}

fn picture_window(lock: &mut PhaseLock, period: i64, lead: i64) -> i64 {
    lock.on_report(&Report {
        frames: 30,
        period_ns: period as u32,
        lead_ns: lead as i32,
        spread_ns: 550_000,
    });
    (0..30)
        .map(|_| lock.next_interval_ns(period) - period)
        .sum()
}

#[test]
fn a_picture_move_that_did_not_change_the_lead_is_not_repeated() {
    // At 60 fps on 120 Hz the report covers a held turn (two refreshes).
    // Taking the next picture of a 120 fps game can move the turn along
    // with it. Another move would only stretch a frame to three refreshes
    // at every report, without gaining any room before the latch.
    let mut lock = PhaseLock::default();
    lock.set_step(GAME);
    assert_eq!(picture_window(&mut lock, SIXTY, 600_000), GAME);
    for window in 0..20 {
        lock.set_step(GAME);
        let lead = if window % 2 == 0 { 580_000 } else { 600_000 };
        assert_eq!(picture_window(&mut lock, SIXTY, lead), 0, "window {window}");
    }
    assert!(lock.drift_ns.unwrap().abs() < 1_000);
    // A real change in where frames land lets the lock move them again.
    assert_eq!(picture_window(&mut lock, SIXTY, -3_000_000), GAME);
}

#[test]
fn a_new_source_or_refresh_can_move_a_previously_unmoved_picture() {
    for source_changed in [false, true] {
        let mut lock = PhaseLock::default();
        lock.set_step(GAME);
        assert_eq!(picture_window(&mut lock, SIXTY, 600_000), GAME);
        assert_eq!(picture_window(&mut lock, SIXTY, 600_000), 0);
        assert_eq!(picture_window(&mut lock, SIXTY, 600_000), 0);
        if source_changed {
            lock.set_step(SIXTY / 3);
            assert_eq!(picture_window(&mut lock, SIXTY, 600_000), 2 * (SIXTY / 3));
        } else {
            assert_eq!(picture_window(&mut lock, 16_683_333, 600_000), GAME);
        }
    }
}

#[test]
fn an_effective_picture_move_can_arrive_a_report_late_and_keep_following_drift() {
    for stale in [false, true] {
        let mut lock = PhaseLock::default();
        lock.set_step(GAME);
        let mut lead = 600_000;
        assert_eq!(picture_window(&mut lock, SIXTY, lead), GAME);
        if stale {
            assert_eq!(picture_window(&mut lock, SIXTY, lead), 0);
        }
        // On 60 Hz the same move gains a different place before the latch.
        lead -= GAME;
        assert_eq!(picture_window(&mut lock, SIXTY, lead), 0);
        assert_eq!(lock.drift_ns, Some(0));
        // The game now runs 10 us early per frame, enough to need a further
        // move in these 20 windows. Account for the actual shift of each one.
        let mut total = 0;
        for _ in 0..20 {
            lead = wrap_half(lead + 30 * 10_000, SIXTY);
            let shift = picture_window(&mut lock, SIXTY, lead);
            lead = wrap_half(lead - shift, SIXTY);
            total += shift;
        }
        assert_eq!(total, GAME);
        assert!((lock.drift_ns.unwrap() - 10_000).abs() < 100);
    }
}

#[test]
fn a_correction_left_from_one_mode_never_applies_in_the_other() {
    let report = |lead_ns: i64| Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: lead_ns as i32,
        spread_ns: 0,
    };
    // Frames at the latch ask for 750 us earlier, 250 us a frame. When the source turns into a
    // 120 fps game, the rest is dropped instead of moving the frames 500 us at once, and so is
    // the trim, which step mode never uses.
    let mut lock = PhaseLock::default();
    lock.on_report(&report(0));
    lock.trim_ns = 150_000;
    assert_eq!(
        lock.next_interval_ns(SIXTY),
        SIXTY + 150_000 - PhaseLock::MAX_STEP_NS
    );
    lock.set_step(GAME);
    assert_eq!(lock.next_interval_ns(SIXTY), SIXTY);
    // Late frames of the game move a picture later; when the game stops, that move is dropped
    // rather than trickled out a quarter millisecond a frame.
    lock.on_report(&report(-3_000_000));
    assert_eq!(lock.pending_ns, GAME);
    let trim = lock.trim_ns;
    lock.set_step(0);
    assert_eq!(lock.next_interval_ns(SIXTY), SIXTY + trim);
    // The same step again changes nothing.
    lock.set_step(GAME);
    lock.on_report(&report(-3_000_000));
    lock.set_step(GAME);
    assert_eq!(lock.pending_ns, GAME);
}

#[test]
fn one_window_off_leaves_a_learned_trim_alone() {
    // 59.94 against 60 Hz: the trim learns about 17 us a frame, far from its limit.
    let mut lock = PhaseLock::default();
    retroid(&mut lock, 1_000, DESKTOP, 0..0, 30, 1);
    let report = |lead_ns: i64| Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: lead_ns as i32,
        spread_ns: 0,
    };
    lock.on_report(&report(PhaseLock::DEFAULT_MARGIN_NS + 1_000_000));
    let learned = lock.trim_ns;
    assert!(
        (10_000..=SIXTY / 200).contains(&learned.abs()),
        "trim {learned}"
    );
    let drift = lock.drift_ns.expect("a measured drift");
    // One window half a refresh off: the trim and the drift stay through it and the window
    // after (which jumps back from it), and the one after that goes on from them.
    lock.on_report(&report(
        PhaseLock::DEFAULT_MARGIN_NS + 1_000_000 - SIXTY / 2 - 1,
    ));
    assert_eq!((lock.trim_ns, lock.drift_ns), (learned, Some(drift)));
    lock.on_report(&report(PhaseLock::DEFAULT_MARGIN_NS + 1_000_000));
    assert_eq!((lock.trim_ns, lock.drift_ns), (learned, Some(drift)));
    lock.on_report(&report(PhaseLock::DEFAULT_MARGIN_NS + 1_000_000));
    let trim = learned + 1_000_000 / 30 / 16;
    assert_eq!(lock.trim_ns, trim + (drift - trim) / 4);
}

#[test]
fn a_report_without_a_refresh_period_changes_nothing() {
    for step in [0, GAME] {
        let mut lock = PhaseLock::default();
        lock.set_step(step);
        lock.on_report(&Report {
            frames: 30,
            period_ns: 0,
            lead_ns: 0,
            spread_ns: 0,
        });
        assert!(!lock.locked(), "step {step}");
        assert_eq!(lock.next_interval_ns(SIXTY), SIXTY, "step {step}");
    }
}

#[test]
fn the_extra_room_keeps_a_wide_cluster_inside_half_a_refresh() {
    // A spread of 7 ms on a 60 Hz screen leaves no room: the cluster would cross the wrap.
    let mut window = SlackWindow::default();
    for i in 0..30 {
        window.push(1_000_000 + (i % 10) * 900_000, 16_666_667);
    }
    let plain = window.clone().report(10).unwrap();
    let paced = window.report_over(10, 500_000_000).unwrap();
    assert!(plain.spread_ns >= 7_000_000);
    assert_eq!(paced.lead_ns, plain.lead_ns);
}

/// Simulates a 1:1 high-refresh display (240, 360, or 480 Hz) reporting over every 0.5 s via
/// `SlackWindow::report_over`, returning `(settled_slacks, final_trim_ns, mean_settled_interval)`.
fn simulate_high_hz(
    hz: i64,
    ppm: i64,
    jitter_ns: i64,
    seconds: i64,
    latch_phase_ns: i64,
) -> (Vec<i64>, i64, i64) {
    let period = 1_000_000_000 / hz;
    let window_frames = (hz / 2) as usize;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ hz as u64);
    let mut lock = PhaseLock::default();
    let mut window = SlackWindow::default();
    let latency_ns = 10_000_000;
    let mut host_time: i64 = 0;
    let mut in_flight: Vec<(usize, Report)> = Vec::new();
    let total_frames = (seconds * hz) as usize;
    let settle_after = (10 * hz) as usize;
    let mut settled = Vec::new();
    let mut interval_sum: i64 = 0;
    let mut interval_count: i64 = 0;
    for frame in 0..total_frames {
        let capture = host_time + host_time * ppm / 1_000_000;
        let ready = capture + latency_ns + rng.jitter(jitter_ns);
        let slack = (latch_phase_ns - ready).rem_euclid(period);
        if frame >= settle_after {
            settled.push(slack);
        }
        window.push(slack, period);
        if window.len() == window_frames {
            let report = window
                .report_over(10, window_frames as i64 * period)
                .unwrap();
            assert!(
                Report::decode(&report.encode()).is_some(),
                "{hz} Hz report must be valid"
            );
            in_flight.push((frame + 5, report));
        }
        while let Some(&(due, report)) = in_flight.first() {
            if due > frame {
                break;
            }
            in_flight.remove(0);
            lock.on_report(&report);
        }
        let interval = lock.next_interval_ns(period);
        if frame >= settle_after {
            interval_sum += interval;
            interval_count += 1;
        }
        host_time += interval;
    }
    (settled, lock.trim_ns, interval_sum / interval_count)
}

#[test]
fn high_refresh_displays_converge_cleanly_without_spinning() {
    // 240 Hz (4.17 ms), 360 Hz (2.78 ms), and 480 Hz (2.08 ms): target caps at period/3 so
    // >333 Hz displays never saturate trim_ns at -period/100 (-1% continuous spin).
    for (hz, jitter_ns) in [(240, 150_000), (360, 100_000), (480, 80_000)] {
        let period = 1_000_000_000 / hz;
        for ppm in [0, 167, -167] {
            let (mut settled, trim_ns, mean_interval) =
                simulate_high_hz(hz, ppm, jitter_ns, 30, period / 2);
            let expected_trim = -period * ppm / 1_000_000;
            // Must track clock drift closely instead of pegging at -period / 100.
            assert!(
                trim_ns.abs() < period / 200,
                "{hz} Hz ppm {ppm}: trim_ns {trim_ns} spun toward -1% limit (-{})",
                period / 100
            );
            assert!(
                (trim_ns - expected_trim).abs() < 5_000,
                "{hz} Hz ppm {ppm}: trim_ns {trim_ns} vs expected {expected_trim}"
            );
            assert!(
                (mean_interval - (period + expected_trim)).abs() < 5_000,
                "{hz} Hz ppm {ppm}: mean interval {mean_interval} vs {}",
                period + expected_trim
            );
            let low = percentile(&mut settled, 1);
            let high = percentile(&mut settled, 99);
            let target = period / 3;
            assert!(
                low > 0 && high < period * 2 / 3,
                "{hz} Hz ppm {ppm}: slack {low}..{high} did not stay locked before latch (target {target})"
            );
        }
    }
}

#[test]
fn circular_wrap_keeps_early_jitter_at_240hz_stable() {
    // At 240 Hz (period = 4.167 ms, period/2 = 2.083 ms), an early frame arriving 2.3 ms before
    // latch wraps in SlackWindow::report to lead_ns = -1.867 ms. Circular error computation must
    // see it as +0.91 ms early (positive error -> gently pull later) instead of flipping sign into
    // an aggressive negative pull-earlier kick.
    const P240: i64 = 4_166_667;
    let target = P240 / 3; // 1_388_889 ns
    let mut lock = PhaseLock::default();
    let report = |lead_ns: i64, spread_ns: u32| Report {
        frames: 120,
        period_ns: P240 as u32,
        lead_ns: lead_ns as i32,
        spread_ns,
    };

    // Start locked cleanly at target.
    lock.on_report(&report(target, 200_000));
    assert_eq!((lock.pending_ns, lock.trim_ns), (0, 0));

    // Early arrival at 2.3 ms before latch -> wrapped lead_ns = 2_300_000 - P240 = -1_866_667.
    let wrapped_early = 2_300_000 - P240;
    lock.on_report(&report(wrapped_early, 200_000));
    let expected_error = 2_300_000 - target; // +911_111 ns (early, NOT late!)
    assert_eq!(lock.error_ns, expected_error);
    assert!(
        lock.pending_ns > 0 && lock.pending_ns == expected_error / 2,
        "early arrival past period/2 must pull later (+), got pending_ns={}",
        lock.pending_ns
    );
    assert!(
        lock.trim_ns >= 0,
        "early arrival must not push trim negative: {}",
        lock.trim_ns
    );

    // Sustained early jitter at 240 Hz (up to +/-1.2 ms around target, crossing period/2 = 2.08 ms)
    // must remain stably locked with zero sign-flip spin.
    let mut lock = PhaseLock::default();
    let mut window = SlackWindow::default();
    let mut host_time: i64 = 0;
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut in_flight: Vec<(usize, Report)> = Vec::new();
    let mut settled = Vec::new();
    for frame in 0..240 * 30 {
        // Inject periodic early bursts (1.0 ms early) on top of normal jitter.
        let burst = if (frame / 120) % 5 == 2 {
            -1_000_000
        } else {
            0
        };
        let ready = host_time + 10_000_000 + burst + rng.jitter(150_000);
        let slack = (target - ready).rem_euclid(P240);
        if frame >= 240 * 10 {
            settled.push(slack);
        }
        window.push(slack, P240);
        if window.len() == 120 {
            in_flight.push((frame + 4, window.report_over(10, 120 * P240).unwrap()));
        }
        while let Some(&(due, r)) = in_flight.first() {
            if due > frame {
                break;
            }
            in_flight.remove(0);
            lock.on_report(&r);
        }
        host_time += lock.next_interval_ns(P240);
    }
    assert!(
        lock.trim_ns.abs() < P240 / 400,
        "240 Hz early jitter must not spin trim: {}",
        lock.trim_ns
    );
    let low = percentile(&mut settled, 5);
    let high = percentile(&mut settled, 95);
    assert!(
        low > 0 && high < P240 * 3 / 4,
        "240 Hz early jitter slack out of range: {low}..{high}"
    );
}

#[test]
fn pinned_negative_trim_recovers_at_90hz_and_120hz_with_decode_jitter() {
    // Regression for Rubylight #176: at 120 Hz (~60 frames / 0.5 s report), a trim at the old
    // -period/100 limit (-83 us/frame -> 8.25 ms, ~121.2 fps) shifted phase by 5 ms > period/2
    // every window, tripping jumped/spread guards and pinning the lock ~1% fast indefinitely.
    for (hz, jitter_ns) in [(90_i64, 1_500_000_i64), (120, 1_500_000), (120, 200_000)] {
        let period = 1_000_000_000 / hz;
        let window_frames = (hz / 2) as usize;
        for start_sign in [-1_i64, 1] {
            let mut rng = Rng(0x517c_c1b7_2722_0a95 ^ (hz as u64) ^ (start_sign as u64));
            let mut lock = PhaseLock::default();
            lock.on_report(&Report {
                frames: window_frames as u16,
                period_ns: period as u32,
                lead_ns: 0,
                spread_ns: 0,
            });
            lock.pending_ns = 0;
            lock.trim_ns = start_sign * (period / 100);
            let mut window = SlackWindow::default();
            let mut host_time: i64 = 0;
            let mut in_flight: Vec<(usize, Report)> = Vec::new();
            let total_frames = (hz * 20) as usize;
            let settle_after = (hz * 10) as usize;
            let mut interval_sum: i64 = 0;
            let mut interval_count: i64 = 0;
            for frame in 0..total_frames {
                let ready = host_time + 10_000_000 + rng.jitter(jitter_ns);
                let slack = (period / 2 - ready).rem_euclid(period);
                window.push(slack, period);
                if window.len() == window_frames {
                    in_flight.push((
                        frame + 4,
                        window
                            .report_over(10, window_frames as i64 * period)
                            .unwrap(),
                    ));
                }
                while let Some(&(due, report)) = in_flight.first() {
                    if due > frame {
                        break;
                    }
                    in_flight.remove(0);
                    lock.on_report(&report);
                }
                let interval = lock.next_interval_ns(period);
                if frame >= settle_after {
                    interval_sum += interval;
                    interval_count += 1;
                }
                host_time += interval;
            }
            let mean_interval = interval_sum / interval_count;
            assert!(
                lock.trim_ns.abs() < period / 500,
                "{hz} Hz jitter {jitter_ns} sign {start_sign}: trim stayed wedged at {}",
                lock.trim_ns
            );
            assert!(
                (mean_interval - period).abs() < 20_000,
                "{hz} Hz jitter {jitter_ns} sign {start_sign}: mean interval {mean_interval} vs {period}"
            );
        }
    }
}

#[test]
fn trim_limit_bounds_per_window_phase_shift_across_refresh_rates() {
    // Persistent worst-case error must never push trim_ns past a sixth of a refresh per 0.5 s
    // window, so trim alone can never wrap phase across period/2.
    for hz in [60_i64, 90, 120, 240, 480] {
        let period = 1_000_000_000 / hz;
        let frames = (hz / 2) as u16;
        let mut lock = PhaseLock::default();
        for _ in 0..40 {
            lock.on_report(&Report {
                frames,
                period_ns: period as u32,
                lead_ns: 0,
                spread_ns: 200_000,
            });
            for _ in 0..frames {
                let _ = lock.next_interval_ns(period);
            }
        }
        assert!(
            lock.trim_ns.abs() * i64::from(frames) <= period / 6,
            "{hz} Hz: trim {} * {} exceeds period/6 ({})",
            lock.trim_ns,
            frames,
            period / 6
        );
    }
}

#[test]
fn discrete_step_bounds_fractional_mismatches_and_uses_full_source_picture_intervals() {
    // 1) Fractional broadcast mismatch in both directions (59.94 Hz and 60.06 Hz) at exact
    // target - 1 ns must never request a full-frame drop (count == pictures).
    for (pictures, step_ns, period_ns) in [
        (2i64, 8_333_333i64, 16_683_350i64), // 120->60 on 59.94 Hz
        (2, 8_333_333, 16_650_000),          // 120->60 on 60.06 Hz
        (3, 5_555_555, 16_683_350),          // 180->60 on 59.94 Hz
        (3, 5_555_555, 16_650_000),          // 180->60 on 60.06 Hz
    ] {
        let mut lock = PhaseLock::default();
        lock.set_step_with_max(step_ns, pictures - 1);
        let lead = PhaseLock::DEFAULT_MARGIN_NS - 1;
        lock.on_report(&Report {
            frames: 30,
            period_ns: period_ns as u32,
            lead_ns: lead as i32,
            spread_ns: 0,
        });
        assert!(
            lock.pending_ns > 0 && lock.pending_ns <= (pictures - 1) * step_ns,
            "pictures={pictures} period={period_ns}: pending={} exceeded max {}",
            lock.pending_ns,
            (pictures - 1) * step_ns
        );
        assert_eq!(
            lock.pending_ns % step_ns,
            0,
            "move must be a whole number of source pictures"
        );
    }

    // 2) Multi-refresh report (120 fps game -> 60 fps stream -> 180 Hz display, and
    // 180 fps game -> 60 fps stream -> 240 Hz display): pending_ns must be k * step_ns (full
    // source picture interval), NOT k * (step_ns % period).
    let mut lock_180 = PhaseLock::default();
    lock_180.set_step_with_max(8_333_333, 1);
    lock_180.on_report(&Report {
        frames: 30,
        period_ns: 5_555_555,
        lead_ns: PhaseLock::DEFAULT_MARGIN_NS as i32 - 500_000,
        spread_ns: 0,
    });
    assert_eq!(
        lock_180.pending_ns, 8_333_333,
        "120->60->180 Hz must step by a full 8.33 ms picture"
    );

    let mut lock_240 = PhaseLock::default();
    lock_240.set_step_with_max(5_555_555, 2);
    lock_240.on_report(&Report {
        frames: 30,
        period_ns: 4_166_666,
        lead_ns: 1_000_000,
        spread_ns: 0,
    });
    assert!(
        lock_240.pending_ns == 5_555_555 || lock_240.pending_ns == 11_111_110,
        "180->60->240 Hz must step by 1 or 2 full 5.56 ms pictures, got {}",
        lock_240.pending_ns
    );

    // 3) Switching 2x <-> 3x clears any pending step from the previous source cadence.
    lock_240.set_step_with_max(8_333_333, 1);
    assert_eq!((lock_240.pending_ns, lock_240.hold_frames), (0, 0));
    assert_eq!(lock_240.lead_before_move_ns, None);
}

#[test]
fn wide_spread_suppresses_proportional_step_and_three_jumps_clear_drift_baseline() {
    // 1) Wide spread (> period / 2) in continuous mode must not apply proportional pending_ns.
    let mut lock = PhaseLock::default();
    lock.on_report(&Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: 0,
        spread_ns: 9_000_000,
    });
    assert_eq!(lock.pending_ns, 0);

    // 2) At 240 Hz, three narrow jumped reports followed by normal reports must reset the drift
    // baseline so accumulated drift over 480 frames cannot alias across period / 2 into negative drift.
    let period = 4_166_667i64;
    let target = period / 3;
    let mut lock = PhaseLock::default();
    lock.on_report(&Report {
        frames: 120,
        period_ns: period as u32,
        lead_ns: (target + 1_500_000) as i32,
        spread_ns: 100_000,
    });
    for _ in 0..3 {
        for _ in 0..120 {
            let _ = lock.next_interval_ns(period);
        }
        // Jump across period/2 in error space with narrow spread three times in a row -> skipped_trim >= 3.
        let jumped_lead = if lock.error_ns >= 0 {
            target - 1_500_000
        } else {
            target + 1_500_000
        };
        lock.on_report(&Report {
            frames: 120,
            period_ns: period as u32,
            lead_ns: jumped_lead as i32,
            spread_ns: 100_000,
        });
    }
    assert_eq!(
        lock.drift_lead_ns, None,
        "skipped_trim >= 3 must clear drift baseline"
    );
    assert_eq!(lock.drift_frames, 0);
    // Next normal report establishes a fresh baseline without aliasing into negative drift.
    for _ in 0..120 {
        let _ = lock.next_interval_ns(period);
    }
    lock.on_report(&Report {
        frames: 120,
        period_ns: period as u32,
        lead_ns: 1_500_000,
        spread_ns: 100_000,
    });
    assert_eq!(
        lock.drift_ns, None,
        "first post-reset report only establishes baseline"
    );
    for _ in 0..120 {
        let _ = lock.next_interval_ns(period);
    }
    // +5 us/frame true drift = +600 us over 120 frames.
    lock.on_report(&Report {
        frames: 120,
        period_ns: period as u32,
        lead_ns: 2_100_000,
        spread_ns: 100_000,
    });
    assert!(
        lock.drift_ns.is_some_and(|d| d > 0),
        "positive drift must not alias negative after skipped_trim reset: {:?}",
        lock.drift_ns
    );
}

#[test]
fn delayed_negative_pull_does_not_inject_false_negative_drift_through_percentile_window() {
    // Start 3 ms late so the host schedules a real negative pull (`drift_step_ns < -(period/16)`)
    // across a 30-frame 10th-percentile window where 3 pre-pull frames linger in the pipeline:
    // verify `pull_lag` actually triggers, defers drift on the transition window, and recovers ~0
    // true drift once the pre-pull tail flushes.
    let period = SIXTY;
    let mut lock = PhaseLock::default();
    // Window 1: frames start 3 ms late -> drift_lead_ns = Some(-3_000_000), pending_ns = -2.25 ms.
    lock.on_report(&Report {
        frames: 30,
        period_ns: period as u32,
        lead_ns: -3_000_000,
        spread_ns: 100_000,
    });
    assert!(lock.drift_lead_ns.is_some());
    assert!(
        lock.pending_ns < -(period / 16),
        "must schedule a large negative pull"
    );
    for _ in 0..30 {
        let _ = lock.next_interval_ns(period);
    }
    assert!(
        lock.drift_step_ns < -(period / 16),
        "applied pull must cross the pull_lag threshold: {}",
        lock.drift_step_ns
    );
    // Window 2: 3 old low-slack frames still pin the 10th percentile at -3_000_000 even though the
    // remaining 27 frames already moved earlier by +2.25 ms. pull_lag defers drift measurement.
    lock.on_report(&Report {
        frames: 30,
        period_ns: period as u32,
        lead_ns: -3_000_000,
        spread_ns: 2_250_000,
    });
    assert_eq!(
        lock.drift_ns, None,
        "pull_lag must defer drift measurement on the pinned transition window"
    );
    assert_eq!(
        lock.drift_frames, 30,
        "baseline and accumulated span are kept for the clean next window"
    );
    for _ in 0..30 {
        let _ = lock.next_interval_ns(period);
    }
    // Window 3: pre-pull frames flushed; lead reflects the full applied negative pull with zero true drift.
    let expected_lead = -3_000_000 - lock.drift_shift_ns;
    lock.on_report(&Report {
        frames: 30,
        period_ns: period as u32,
        lead_ns: wrap_half(expected_lead, period) as i32,
        spread_ns: 100_000,
    });
    assert!(
        lock.drift_ns.is_some_and(|d| d.abs() < 1_000),
        "spanning across pull_lag must recover ~0 true drift instead of false negative drift: {:?}",
        lock.drift_ns
    );
}

#[test]
fn suppressed_multi_window_gap_at_240hz_rebaselines_without_half_refresh_drift_aliasing() {
    // Regression: client-side SteadyReports suppression can silence 3 consecutive 120-frame
    // windows at 240 Hz (480 frames elapsed). With +5,000 ns/frame true drift, +2.4 ms wraps
    // across period/2 (2.083 ms) to -1.767 ms; PhaseLock must rebaseline instead of estimating
    // negative drift (-920 ns/frame).
    let period = 4_166_667i64;
    let frames = 120u16;
    let true_drift = 5_000i64;
    let mut lock = PhaseLock::default();
    let mut lead = 1_400_000i64;
    lock.on_report(&Report {
        frames,
        period_ns: period as u32,
        lead_ns: lead as i32,
        spread_ns: 100_000,
    });
    // Simulate 3 suppressed windows + 1 resuming window = 480 frames with no intervening reports.
    for _ in 0..(4 * i64::from(frames)) {
        let interval = lock.next_interval_ns(period);
        lead = wrap_half(lead + true_drift - (interval - period), period);
    }
    lock.on_report(&Report {
        frames,
        period_ns: period as u32,
        lead_ns: lead as i32,
        spread_ns: 100_000,
    });
    assert_eq!(
        lock.drift_ns, None,
        "480-frame span at 240 Hz permits half-refresh aliasing and must rebaseline"
    );
    // Subsequent clean windows recover positive drift in the true direction (the first window
    // after a wrapped negative error may defer once via pull_lag while pulling back to target,
    // and the resulting 240-frame multi-window span rebaselines safely before measuring cleanly).
    for _ in 0..3 {
        for _ in 0..i64::from(frames) {
            let interval = lock.next_interval_ns(period);
            lead = wrap_half(lead + true_drift - (interval - period), period);
        }
        lock.on_report(&Report {
            frames,
            period_ns: period as u32,
            lead_ns: lead as i32,
            spread_ns: 100_000,
        });
    }
    assert!(
        lock.drift_ns.is_some_and(|d| d > 4_000),
        "post-rebaseline windows must measure positive drift (~+5000 ns/frame): {:?}",
        lock.drift_ns
    );

    // 480 Hz (2,083,333 ns, 240 frames/report) with +2,500 ns/frame true drift (~1200 ppm) and
    // just ONE suppressed window (480 frames elapsed): displacement exceeds period/2 (1.04 ms)
    // and must rebaseline instead of aliasing drift/trim negative.
    let period_480 = 2_083_333i64;
    let frames_480 = 240u16;
    let drift_480 = 2_500i64;
    let mut lock_480 = PhaseLock::default();
    let mut lead_480 = 694_444i64;
    lock_480.on_report(&Report {
        frames: frames_480,
        period_ns: period_480 as u32,
        lead_ns: lead_480 as i32,
        spread_ns: 50_000,
    });
    // First normal drifting window learns positive drift & trim.
    for _ in 0..i64::from(frames_480) {
        let interval = lock_480.next_interval_ns(period_480);
        lead_480 = wrap_half(lead_480 + drift_480 - (interval - period_480), period_480);
    }
    lock_480.on_report(&Report {
        frames: frames_480,
        period_ns: period_480 as u32,
        lead_ns: lead_480 as i32,
        spread_ns: 50_000,
    });
    let prev_drift = lock_480
        .drift_ns
        .expect("first 480 Hz window measures drift");
    let prev_trim = lock_480.trim_ns;
    assert!(prev_drift > 0 && prev_trim >= 0);
    // One suppressed window + one forwarded window = 480 frames elapsed without a report.
    for _ in 0..(2 * i64::from(frames_480)) {
        let interval = lock_480.next_interval_ns(period_480);
        lead_480 = wrap_half(lead_480 + drift_480 - (interval - period_480), period_480);
    }
    lock_480.on_report(&Report {
        frames: frames_480,
        period_ns: period_480 as u32,
        lead_ns: lead_480 as i32,
        spread_ns: 50_000,
    });
    assert_eq!(
        lock_480.drift_ns,
        Some(prev_drift),
        "480 Hz skipped window must rebaseline, not alias drift negative"
    );
    assert_eq!(
        lock_480.trim_ns, prev_trim,
        "480 Hz skipped window must not poison trim negative"
    );

    // Multi-refresh streams (60 fps = 8 refreshes/frame, 120 fps = 4 refreshes/frame, 480 fps = 1)
    // on a 480 Hz physical display with +1,200 ppm drift and ONE lost UDP report (1.0 s = 480
    // physical refreshes): ambiguity guard counts elapsed physical refreshes, not stream frames.
    for (fps, frames_per_win) in [(480i64, 240u16), (120, 60), (60, 30)] {
        let nominal = 1_000_000_000 / fps;
        let drift_per_frame = nominal * 1_200 / 1_000_000;
        let mut lock_mr = PhaseLock::default();
        let mut lead_mr = 694_444i64;
        lock_mr.on_report(&Report {
            frames: frames_per_win,
            period_ns: period_480 as u32,
            lead_ns: lead_mr as i32,
            spread_ns: 50_000,
        });
        // One lost UDP report -> two windows = 1.0 s = 480 physical refreshes without a report.
        for _ in 0..(2 * i64::from(frames_per_win)) {
            let interval =
                lock_mr.next_interval_ns(nominal) + (nominal / period_480 - 1) * period_480;
            lead_mr = wrap_half(lead_mr + drift_per_frame - (interval - nominal), period_480);
        }
        lock_mr.on_report(&Report {
            frames: frames_per_win,
            period_ns: period_480 as u32,
            lead_ns: lead_mr as i32,
            spread_ns: 50_000,
        });
        assert!(
            lock_mr.drift_ns.is_none_or(|d| d >= 0),
            "{fps} fps on 480 Hz lost report must not alias drift negative: {:?}",
            lock_mr.drift_ns
        );
        assert!(
            lock_mr.trim_ns >= 0,
            "{fps} fps on 480 Hz lost report must not poison trim negative: {}",
            lock_mr.trim_ns
        );
    }

    // Consecutive 500 ms reports at 480 fps on 480 Hz with +2,250 ppm drift (exceeds 2,083 ppm
    // 500 ms Nyquist): near-antipode guard rejects the wrapped negative move instead of learning
    // wrong-sign negative drift or trim.
    let mut lock_hi = PhaseLock::default();
    let mut win_hi = SlackWindow::default();
    let mut lead_hi = 694_444i64;
    let drift_2250 = period_480 * 2_250 / 1_000_000; // +4,687 ns/frame
    lock_hi.on_report(&Report {
        frames: frames_480,
        period_ns: period_480 as u32,
        lead_ns: lead_hi as i32,
        spread_ns: 50_000,
    });
    for w in 0..4 {
        for _ in 0..i64::from(frames_480) {
            let interval = lock_hi.next_interval_ns(period_480);
            lead_hi = wrap_half(lead_hi + drift_2250 - (interval - period_480), period_480);
            win_hi.push(lead_hi, period_480);
        }
        let rep = win_hi.report(10).unwrap();
        lock_hi.on_report(&rep);
        assert!(
            lock_hi.drift_ns.is_none_or(|d| d >= 0),
            "480 Hz +2250 ppm window {w} must not learn negative drift: {:?}",
            lock_hi.drift_ns
        );
        assert!(
            lock_hi.trim_ns >= 0,
            "480 Hz +2250 ppm window {w} must not poison trim negative: {}",
            lock_hi.trim_ns
        );
    }

    // Discrete step mode (180 Hz source -> 60 fps stream, step = 5.556 ms) on a 480 Hz display
    // with +2,250 ppm drift: even when no step occurs, near-antipode protection must also apply
    // in discrete mode so estimated drift never flips negative.
    let mut lock_disc = PhaseLock::default();
    let nominal_60 = SIXTY;
    let step_180 = nominal_60 / 3;
    lock_disc.set_step_with_max(step_180, 2);
    let mut win_disc = SlackWindow::default();
    let mut lead_disc = 694_444i64;
    let drift_60_2250 = nominal_60 * 2_250 / 1_000_000;
    lock_disc.on_report(&Report {
        frames: 30,
        period_ns: period_480 as u32,
        lead_ns: lead_disc as i32,
        spread_ns: 50_000,
    });
    for w in 0..4 {
        for _ in 0..30 {
            let interval =
                lock_disc.next_interval_ns(nominal_60) + (nominal_60 / period_480 - 1) * period_480;
            lead_disc = wrap_half(
                lead_disc + drift_60_2250 - (interval - nominal_60),
                period_480,
            );
            win_disc.push(lead_disc, period_480);
        }
        let rep = win_disc.report(10).unwrap();
        lock_disc.on_report(&rep);
        assert!(
            lock_disc.drift_ns.is_none_or(|d| d >= 0),
            "discrete 180Hz->60fps on 480 Hz +2250 ppm window {w} must not learn negative drift: {:?}",
            lock_disc.drift_ns
        );
    }
}

#[test]
fn slack_window_handles_extreme_i64_max_period_without_overflow() {
    let mut window = SlackWindow::default();
    let period = i64::MAX;
    for i in 0..10i64 {
        window.push(period - 1_000 + i * 10, period);
    }
    assert!(window.report(10).is_some());
}

#[test]
fn release_report_sentinel_is_recognized_while_decode_rejects_it() {
    let encoded = Report::RELEASE.encode();
    assert!(Report::is_release(&encoded));
    assert!(Report::RELEASE.is_release_report());
    assert_eq!(
        Report::decode(&encoded),
        None,
        "older hosts reject RELEASE cleanly"
    );
    let valid = Report {
        frames: 30,
        period_ns: SIXTY as u32,
        lead_ns: 1_500_000,
        spread_ns: 100_000,
    }
    .encode();
    assert!(!Report::is_release(&valid));
    assert!(Report::decode(&valid).is_some());
}
