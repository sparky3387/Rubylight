//! What a whole picture under VRR needs besides the beam (`VrrSync::Scan`, Windows): the present
//! must be the only thing left between the picture and the screen.
//!
//! `Streaming::wait_out_scan` waits for the beam to leave the picture's last row and then presents
//! with tearing, into the blanking. Read at the present alone, the beam says too little:
//!
//! - **The flip waits for the picture's drawing.** A present goes to the screen once the GPU has
//!   done the work queued ahead of it. A stream's log from a handheld's integrated GPU (HEVC 4:4:4
//!   at 1080p and 120 fps) put the scan a present starts a median 4.6 ms after the call, up to
//!   19.8 ms. So a picture that has to wait has its drawing finished meanwhile (`finish_drawing`),
//!   and the flip is what remains when it goes out. One that meets an idle display goes out at
//!   once: a late flip starts that display's scan late, and tears nothing.
//! - **A flip on its way starts a scan.** While the present before this one has not reached the
//!   screen, a variable refresh display idles and its beam reads as past the last row. A second
//!   present sent then lands in the scan the first one starts, and tears with the display read as
//!   idle. It happens when pictures come back to back: a stream at the display's top rate leaves
//!   the display 0.3 ms between scans at 120 Hz, and a burst from a Wi-Fi link does the rest. So a
//!   present waits for the one before it to start its scan (`on_its_way`), and then for that scan.
//!
//! The counts and times go to the log at the stream's end (`Tally::lines`).
//!
//! A wait that would land past the next picture's due time is handed to the swap chain instead
//! (`scan_wait`): the present goes out with sync interval 1, the swap chain shows it whole at the
//! next refresh, and it returns there, without the tearing landing after the scan's end. Waiting
//! on this thread would show the picture after the next one is due, which can then replace it
//! before it is shown, and at a stream rate equal to the display's each picture would start a scan
//! a landing after the last one ended.

/// How long a present waits for the one before it to start its scan (ns), counted from that
/// present: `scanline::RESTART_WINDOW_NS`, the longest a flip took on the test monitor plus 1 ms.
/// A flip later than this is not waited for, and neither is one that tore into a scan and so
/// started none.
pub const LANDING_LIMIT_NS: u64 = super::scanline::RESTART_WINDOW_NS;

/// Tested presents of the restart check (`scanline::RestartCheck`) that met an idle display and
/// started no scan within `scanline::RESTART_WINDOW_NS`, from which a `VrrSync::Scan` stream
/// presents with sync interval 1 for the rest of the stream (`present::VrrPacing::distrust_scan`).
/// Such a display does not always refresh when a picture reaches it, so the beam does not say when
/// it shows one, and a picture the wait sent into its blanking can still tear. The handheld of
/// Nightjar issue 111 missed 6-9 of about 30 in its sessions that tore with the wait and 0-1 in
/// the one that mostly did not; the 240 Hz VRR monitor and the laptop of our rigs missed none in 58
/// checks and one in 2 others. The check itself turns the stream to its pacing without VRR at
/// `scanline::CHECK_MISSES`.
pub const UNTRUSTED_MISSES: u32 = 3;

/// The displays (by monitor identity, `Scanline::display_id`) whose presents a stream of this run
/// of the app found not starting their scans (`UNTRUSTED_MISSES`). A later stream on one presents
/// with sync interval 1 from its start: a stream at the display's top rate rarely lets it idle,
/// and a check that sees no idle display tests no present (`scanline::RestartCheck::starved`).
/// `main` restores the list from the desktop config and keeps it there (`scan_untrusted.json`), so
/// the next start does too.
static UNTRUSTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Where the untrusted displays are kept between starts: the desktop config directory, set by
/// `main`; None in tests and before the app reads its config.
static KEPT_IN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Adds the displays an earlier run found untrusted (the desktop config's `scan_untrusted.json`),
/// so their first stream on Automatic starts with Windows V-Sync (`distrusts` with `marked`).
/// Entries older versions kept by GDI output name (`\.\DISPLAY1`) are dropped: an output is not a
/// monitor, and another monitor on it must not inherit Windows V-Sync.
pub fn restore(displays: &[String]) {
    let kept: Vec<String> = displays
        .iter()
        .filter(|display| !legacy_output_name(display))
        .cloned()
        .collect();
    let dropped = kept.len() != displays.len();
    let mut untrusted = UNTRUSTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for display in kept {
        if !untrusted.iter().any(|name| name == &display) {
            untrusted.push(display);
        }
    }
    if dropped {
        save(&untrusted);
    }
}

/// Whether `id` is a GDI device name of the kind Nightjar up to 5.4.0 saved (`\.\DISPLAY1`), the
/// shape of `Scanline::device_name`: an output, not a monitor.
fn legacy_output_name(id: &str) -> bool {
    let name = id.trim_start_matches(['\\', '.']);
    name.get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case("DISPLAY"))
        && name.len() > 7
        && name[7..].bytes().all(|byte| byte.is_ascii_digit())
}

/// Keeps the list in `dir`, the desktop config directory, as streams mark more displays.
pub fn keep_in(dir: &std::path::Path) {
    let _ = KEPT_IN.set(dir.to_path_buf());
}

/// Whether a Tear-free VRR stream turns to sync interval 1, and whether `display` is to be
/// remembered as untrusted for later streams: `missed` of the restart check's tested presents
/// started no scan (`UNTRUSTED_MISSES`), or an earlier stream marked the display (`marked`).
/// Only a stream on the beam's wait (`scan`) that `NIGHTJAR_VRR_SYNC` did not set (`forced`)
/// turns.
pub fn distrusts(missed: u32, marked: bool, scan: bool, forced: bool) -> Distrust {
    let seen = missed >= UNTRUSTED_MISSES;
    Distrust {
        turn: scan && !forced && (seen || marked),
        remember: seen,
    }
}

/// `distrusts`'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Distrust {
    pub turn: bool,
    pub remember: bool,
}

/// Remembers that `display`'s presents did not start their scans (`UNTRUSTED`), and keeps it in
/// the desktop config for the next start when `main` named the folder (`keep_in`).
pub fn remember_untrusted(display: &str) {
    let mut untrusted = UNTRUSTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if untrusted.iter().any(|name| name == display) {
        return;
    }
    untrusted.push(display.to_owned());
    save(&untrusted);
}

/// Forgets that `display`'s presents did not start their scans, in this run and in the desktop
/// config: Whole frames under VRR was set to Nightjar's wait, which does not take the display
/// check's switch to Windows V-Sync. (A wait that would cost the next picture its turn presents
/// with sync interval 1, `scan_wait`, but that is the wait's own budget, not this switch.)
pub fn clear_untrusted(display: &str) {
    let mut untrusted = UNTRUSTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = untrusted.len();
    untrusted.retain(|name| name != display);
    if untrusted.len() != before {
        save(&untrusted);
    }
}

/// Forgets every display found not starting its scans, in this run and in the desktop config:
/// Whole frames under VRR was set to Nightjar's wait, which does not take the display check's
/// switch to Windows V-Sync.
pub fn clear_all() {
    let mut untrusted = UNTRUSTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if untrusted.is_empty() && KEPT_IN.get().is_none() {
        return;
    }
    untrusted.clear();
    let Some(dir) = KEPT_IN.get() else { return };
    if let Err(e) =
        crate::config::Store::at(dir.clone()).and_then(|store| store.clear_scan_untrusted(None))
    {
        eprintln!(
            "nightjar: could not clear {}: {e}",
            dir.join("scan_untrusted.json").display()
        );
    }
}

/// Writes `untrusted` to the desktop config, when `main` named the folder (`keep_in`).
fn save(untrusted: &[String]) {
    let Some(dir) = KEPT_IN.get() else { return };
    let saved = crate::config::Store::at(dir.clone()).and_then(|store| {
        store.save_scan_untrusted(&crate::config::ScanUntrusted {
            displays: untrusted.to_vec(),
        })
    });
    if let Err(e) = saved {
        eprintln!(
            "nightjar: could not keep {} in {}: {e}",
            untrusted
                .last()
                .map_or("the untrusted displays", String::as_str),
            dir.join("scan_untrusted.json").display()
        );
    }
}

/// Whether a stream of this run found `display`'s presents not starting their scans.
pub fn untrusted(display: &str) -> bool {
    UNTRUSTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|name| name == display)
}

/// How long the drawing of a picture is waited for (ns) before its present goes out regardless:
/// two pictures of a 60 fps stream.
pub const DRAWING_LIMIT_NS: u64 = 33_000_000;

/// Presents in a row whose predecessor started no scan in time before the wait for it rests:
/// the display does not scan on this window's presents, and each wait would cost up to
/// `LANDING_LIMIT_NS` for nothing.
pub const GIVE_UPS_IN_A_ROW: u32 = 3;

/// Presents the wait rests for after that, before it is tried again.
pub const REST_PRESENTS: u32 = 300;

/// How far past the first reading's estimate the wait for a scan under way may run (ns) before
/// the present goes out regardless: a reading can be wrong (a mode switch, a wrapped counter),
/// and a sleep can overshoot. The wait is at most one scan plus this.
pub const SCAN_WAIT_SLACK_NS: u64 = 1_000_000;

/// How long a tearing present takes to reach the screen (ns) until the stream has measured its
/// own (`Tally::landing`): the handheld of Nightjar issue 111 started its scan 1.4 ms after the
/// present at the median (4.6 ms in its first log), the 240 Hz test monitor 0.4 ms. A wait that
/// lands past the next picture's due time is what `scan_wait` turns into a latched present.
pub const TEAR_LANDING_NS: u64 = 2_000_000;

/// Waits for a scan under way longer than this sleep most of it (ns)...
const SLEEP_FROM_NS: u64 = 900_000;
/// ...and spin the last 0.6 ms, reading the beam: `SDL_DelayNS` uses Windows' high-resolution
/// waitable timer (~0.5 ms granularity), so 0.6 ms still catches a sleep overshoot without landing
/// in the next scan's rows while cutting spin time by 40% vs 1 ms.
const SPIN_LAST_NS: u64 = 600_000;

/// What the wait for a scan under way does next (`Streaming::wait_out_scan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanStep {
    /// The beam has left the picture's last row: present.
    Go,
    /// Sleep this long (ns), then read the beam again.
    Sleep(u64),
    /// Read the beam again at once.
    Spin,
    /// The wait reached its limit with the beam still in the picture's rows, or the scan line
    /// could not be read: present anyway, counted (`Tally::cut_short`).
    CutShort,
}

/// The next step of a wait for a scan under way, from the latest reading (`left_ns`: how long the
/// beam takes to leave the last row, None once it has; `Beam::scan_left_ns`), `read` false when
/// the scan line gave no reading, the time waited so far and the wait's limit. The beam is read
/// again after every sleep, so a wait follows the scan to its end instead of trusting one reading.
/// Nightjar 5.4.1 capped this wait at 2 ms, which let a picture that met a scan under way on a
/// 120 Hz panel (8 ms a scan) go out into it and tear (Nightjar issue 111).
pub fn scan_step(left_ns: Option<u64>, read: bool, waited_ns: u64, limit_ns: u64) -> ScanStep {
    if !read {
        return ScanStep::CutShort;
    }
    let Some(left) = left_ns else {
        return ScanStep::Go;
    };
    if waited_ns >= limit_ns {
        return ScanStep::CutShort;
    }
    if left > SLEEP_FROM_NS {
        ScanStep::Sleep((left - SPIN_LAST_NS).min(limit_ns - waited_ns))
    } else {
        ScanStep::Spin
    }
}

/// What a present that meets a scan under way does about it (`scan_wait`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanWait {
    /// Wait for the beam to leave the last row, then present with tearing: the picture lands
    /// `landing_ns` after the wait ends, still before the next picture is due.
    Wait,
    /// Present with sync interval 1: the swap chain shows the picture whole at the next refresh,
    /// and the present returns there instead of a tearing landing later.
    Latch,
}

/// Whether a present with `left_ns` until the scan under way ends waits for it, given `budget_ns`
/// until the next picture is due and `landing_ns` for a tearing present to reach the screen.
///
/// A wait that lands past the next picture's due time (`left_ns + landing_ns > budget_ns`) shows
/// this picture after that time, so the next present can replace it before it is shown: at 120 fps
/// on a 120 Hz panel each picture then starts a scan a landing after the last one ends, about 105
/// a second, and the pacer replaces every eighth. The reporter's 5.5.0 log (Nightjar issue 111,
/// Radeon 890M) had 24,651 frames, 21,313 presents and 3,022 replaced in 213 s, 6.20 ms a wait,
/// and the stream felt like a 60 fps one. Sync interval 1 hands the wait to the swap chain
/// instead: the picture is shown whole at the next refresh, before that time, and the present
/// returns there rather than a landing later. A scan that ends after the next picture is due
/// leaves no present able to keep it, and the latch still ends no later than the wait would.
pub fn scan_wait(left_ns: u64, budget_ns: u64, landing_ns: u64) -> ScanWait {
    if left_ns.saturating_add(landing_ns) <= budget_ns {
        ScanWait::Wait
    } else {
        ScanWait::Latch
    }
}

/// How long a present has before the next picture is taken to be due (ns): this picture's
/// `due_us` plus one frame (`frame_us`), less `now_us`, converted from µs. 0 once it is late.
pub fn wait_budget_ns(due_us: u64, frame_us: u64, now_us: u64) -> u64 {
    due_us
        .saturating_add(frame_us)
        .saturating_sub(now_us)
        .saturating_mul(1000)
}

/// How long `VrrSync::Scan` may wait inside [`finish_drawing`] (ns) before presenting anyway.
///
/// `finish_drawing` exists only to overlap GPU completion with a wait we already owe (the rest of
/// an active scan `left_ns`, or a previous tearing flip still on its way `flip_wait_ns`). Letting
/// it run up to the full `DRAWING_LIMIT_NS` (33 ms) stalls the CPU past the end of the scan and
/// burns the next frame's budget (on integrated GPUs where `DecodeBridge::wait_on_renderer()`
/// orders the draw behind a cross-device decode fence, eating a 16.7 ms 60 fps budget and forcing
/// `ScanWait::Latch` / sync-interval-1 presents).
///
/// Returns `0` when there is nothing to wait for, when `scan_wait` would already choose
/// `ScanWait::Latch` (sync interval 1 latches on the GPU without tearing, so blocking on the CPU
/// first only risks missing the vblank), or when `budget_ns` has no room left after `landing_ns`.
pub fn drawing_limit_ns(
    left_ns: Option<u64>,
    flip_wait_ns: Option<u64>,
    budget_ns: Option<u64>,
    landing_ns: u64,
) -> u64 {
    if let (Some(left), Some(budget)) = (left_ns, budget_ns)
        && scan_wait(left, budget, landing_ns) == ScanWait::Latch
    {
        return 0;
    }
    let Some(wait_cap) = left_ns.or(flip_wait_ns) else {
        return 0;
    };
    let budget_cap = budget_ns.map_or(DRAWING_LIMIT_NS, |budget| budget.saturating_sub(landing_ns));
    wait_cap.min(budget_cap).min(DRAWING_LIMIT_NS)
}

/// How a wait for a scan under way ended (`wait_out`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waited {
    /// How long it waited (ns).
    pub ns: u64,
    /// It went out before the scan ended (`ScanStep::CutShort`).
    pub cut_short: bool,
    /// It ended with the counter going back to the next scan rather than reading past the last row.
    pub wrapped: bool,
}

/// Waits while the beam of `first` (a reading just now) is in the picture's rows, until it leaves
/// the last one: `read` reads the scan line again, `sleep` sleeps that many ns and `elapsed` is
/// the time since the wait began (ns), so tests run it on a simulated beam. None when `first` is
/// past the last row already. A counter that goes back has begun the next scan without reading
/// past the last row (a display that scans back to back): the scan waited for has ended.
pub fn wait_out(
    beam: &super::scanline::Beam,
    first: super::scanline::Sample,
    mut read: impl FnMut() -> Option<super::scanline::Sample>,
    mut sleep: impl FnMut(u64),
    mut elapsed: impl FnMut() -> u64,
) -> Option<Waited> {
    let first_left = beam.scan_left_ns(&first)?;
    let limit = first_left + SCAN_WAIT_SLACK_NS;
    let (mut left, mut read_ok, mut line, mut wrapped) =
        (Some(first_left), true, first.line, false);
    loop {
        match scan_step(left, read_ok, elapsed(), limit) {
            ScanStep::Go => {
                return Some(Waited {
                    ns: elapsed(),
                    cut_short: false,
                    wrapped,
                });
            }
            ScanStep::CutShort => {
                return Some(Waited {
                    ns: elapsed(),
                    cut_short: true,
                    wrapped: false,
                });
            }
            ScanStep::Sleep(ns) => sleep(ns),
            ScanStep::Spin => {
                // ~2.5 us pause burst cuts kernel D3DKMTGetScanLine syscall rate ~8x at 240 Hz
                // while preserving sub-3 us scanline precision.
                for _ in 0..256 {
                    std::hint::spin_loop();
                }
            }
        }
        let reading = read();
        read_ok = reading.is_some();
        left = reading.and_then(|reading| {
            wrapped = reading.line < line;
            line = reading.line;
            if wrapped {
                None
            } else {
                beam.scan_left_ns(&reading)
            }
        });
    }
}

/// Polls for the previous present's scan to begin, sleeping up to 250 us between readings instead
/// of spinning 100% CPU for up to `LANDING_LIMIT_NS`: once the scan starts it takes 4-8 ms anyway
/// and `beam.since_scan_ns` computes exact landing time regardless of poll phase.
pub fn wait_landing(
    beam: &super::scanline::Beam,
    initial: super::scanline::Sample,
    limit: std::time::Duration,
    mut read: impl FnMut() -> Option<super::scanline::Sample>,
    mut sleep: impl FnMut(u64),
) -> (super::scanline::Sample, u64, bool) {
    let begun = std::time::Instant::now();
    let mut last = initial;
    let landed = loop {
        if let Some(reading) = read() {
            last = reading;
            if beam.scan_left_ns(&last).is_some() {
                break true;
            }
        }
        let remaining = limit.saturating_sub(begun.elapsed());
        if remaining.is_zero() {
            break false;
        }
        sleep(remaining.as_nanos().min(250_000) as u64);
    };
    (last, begun.elapsed().as_nanos() as u64, landed)
}

/// Whether the present issued `since_present_ns` ago has not started a scan yet, from a reading
/// of an idling display whose last scan began `since_scan_ns` ago (`Beam::since_scan_ns`; the
/// counter keeps walking while the display idles). A present is issued when the beam has left the
/// last row, a whole `scan_ns` after its scan began, so the scan seen is the old one when it began
/// that much before the present and the new one when it began after it: half a scan tells them
/// apart with room on both sides.
pub fn on_its_way(since_scan_ns: u64, since_present_ns: u64, scan_ns: u64) -> bool {
    since_scan_ns > since_present_ns.saturating_add(scan_ns / 2)
}

/// How long the present issued `since_present_ns` ago took to start the scan that began
/// `since_scan_ns` ago (ns). None when that scan is not the present's: it began before the
/// present, or so long after it that the display refreshed by itself in between.
pub fn landing_ns(since_scan_ns: u64, since_present_ns: u64) -> Option<u64> {
    let took = since_present_ns.checked_sub(since_scan_ns)?;
    (took <= LANDING_LIMIT_NS).then_some(took)
}

/// Times in 0.1 ms steps up to 20 ms, for a median and a "19 of 20" without keeping every one.
#[derive(Clone, Debug)]
pub struct Times {
    steps: [u32; Self::STEPS],
    count: u32,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            steps: [0; Self::STEPS],
            count: 0,
        }
    }
}

impl Times {
    const STEPS: usize = 200;
    const STEP_NS: u64 = 100_000;

    pub fn push(&mut self, ns: u64) {
        let step = ((ns / Self::STEP_NS) as usize).min(Self::STEPS - 1);
        self.steps[step] += 1;
        self.count += 1;
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// The median time (ns), None before the first. The step's upper edge, as `within_ms`.
    pub fn median_ns(&self) -> Option<u64> {
        (self.count > 0).then(|| (self.within_ms(0.5) * 1e6) as u64)
    }

    /// The time `share` of them stayed within (ms), to the step: the step's upper edge, so a time
    /// is never shown shorter than it was. 0 when there are none.
    pub fn within_ms(&self, share: f64) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let wanted = (f64::from(self.count) * share).ceil().max(1.0) as u32;
        let mut seen = 0;
        for (step, count) in self.steps.iter().enumerate() {
            seen += count;
            if seen >= wanted {
                return (step + 1) as f64 * Self::STEP_NS as f64 / 1e6;
            }
        }
        Self::STEPS as f64 * Self::STEP_NS as f64 / 1e6
    }

    fn line(&self) -> String {
        format!(
            "{:.1} ms at the median, 19 of 20 within {:.1} ms",
            self.within_ms(0.5),
            self.within_ms(0.95)
        )
    }
}

/// What the presents of a `VrrSync::Scan` stream met, for the log.
#[derive(Clone, Debug, Default)]
pub struct Tally {
    /// How long the drawing of each picture took to finish after it was asked for.
    pub drawing: Times,
    /// Pictures whose drawing was not finished within `DRAWING_LIMIT_NS`, or could not be asked.
    pub undrawn: u32,
    /// How long a present took to start its scan, where the next present could tell.
    pub landing: Times,
    /// Presents that found the one before still on its way.
    pub behind: u32,
    /// Of those, the ones that waited for it, and how long in all (ns).
    pub waited: (u32, u64),
    /// Presents whose predecessor started no scan within `LANDING_LIMIT_NS`.
    pub gave_up: u32,
    /// Those in a row, and the presents the wait still rests for.
    row: u32,
    rest: u32,
    /// Times the wait went to rest.
    pub rests: u32,
    /// Presents that waited for a scan under way and went out before it ended (`ScanStep::CutShort`).
    pub cut_short: u32,
    /// Waits that ended with the counter going back to the next scan (`Waited::wrapped`).
    pub wrapped: u32,
    /// Presents that went out with sync interval 1 because the wait would have cost the next
    /// picture its turn (`ScanWait::Latch`).
    pub latched: u32,
}

impl Tally {
    /// Whether this present waits for the one before it: not while the wait rests. Counts the
    /// present off the rest.
    pub fn waits(&mut self) -> bool {
        if self.rest == 0 {
            return true;
        }
        self.rest -= 1;
        false
    }

    /// A present waited `ns` for the one before it, which then started its scan (`landed`) or did
    /// not in time. Returns true when the wait goes to rest with this one.
    pub fn waited_for(&mut self, ns: u64, landed: bool) -> bool {
        self.waited.0 += 1;
        self.waited.1 += ns;
        if landed {
            self.row = 0;
            return false;
        }
        self.gave_up += 1;
        self.row += 1;
        if self.row < GIVE_UPS_IN_A_ROW {
            return false;
        }
        self.row = 0;
        self.rest = REST_PRESENTS;
        self.rests += 1;
        true
    }

    /// A present found the one before it on the screen: the give-ups were not in a row.
    pub fn found_landed(&mut self) {
        self.row = 0;
    }

    /// Records how long a present took to start its scan, unless that present went out with sync
    /// interval 1: its scan starts at the next refresh, so the time is the latch's own, not a
    /// tearing present's landing (`landing_ns`).
    pub fn landing_measured(&mut self, took_ns: Option<u64>, latched: bool) {
        if let Some(took) = took_ns.filter(|_| !latched) {
            self.landing.push(took);
        }
    }

    /// Forgets the measured landings: they belong to the display, so a stream moved to another
    /// monitor measures afresh before the wait's budget uses them (`Streaming::display_changed`).
    pub fn forget_landing(&mut self) {
        self.landing = Times::default();
    }

    /// The log's lines at the stream's end, none for a stream that never got this far.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.cut_short > 0 {
            lines.push(format!("VRR: {} presents went out before the scan under way had ended (the wait reached its limit or the scan line could not be read)", self.cut_short));
        }
        if self.wrapped > 0 {
            lines.push(format!("VRR: {} waits ended as the display began its next scan, with no reading past the last row", self.wrapped));
        }
        if self.latched > 0 {
            lines.push(format!("VRR: {} presents went out with sync interval 1 because waiting for the scan would have cost the next picture its turn", self.latched));
        }
        if self.drawing.count() > 0 {
            lines.push(format!("VRR: a picture's drawing was finished before its present, after {} ({} not waited for)",
                self.drawing.line(), self.undrawn));
        } else if self.undrawn > 0 {
            lines.push(format!(
                "VRR: the drawing of {} pictures could not be waited for before their presents",
                self.undrawn
            ));
        }
        if self.landing.count() > 0 {
            lines.push(format!(
                "VRR: a present started its scan after {} ({} timed)",
                self.landing.line(),
                self.landing.count()
            ));
        }
        if self.behind > 0 {
            let each = if self.waited.0 > 0 {
                self.waited.1 as f64 / f64::from(self.waited.0) / 1e6
            } else {
                0.0
            };
            lines.push(format!(
                "VRR: {} presents found the one before still on its way to the screen; {} waited for it, {each:.2} ms each, {} of them for nothing ({} rests of {REST_PRESENTS} presents)",
                self.behind, self.waited.0, self.gave_up, self.rests));
        }
        lines
    }
}

/// Cached D3D11 event query for [`finish_drawing`], owned by the stream so its COM reference
/// drops when the stream ends rather than outliving the renderer in thread-local storage.
#[cfg(windows)]
#[derive(Default)]
pub struct DrawQuery(Option<(usize, windows::Win32::Graphics::Direct3D11::ID3D11Query)>);

#[cfg(not(windows))]
#[derive(Default)]
pub struct DrawQuery;

impl DrawQuery {
    /// Creates an empty D3D11 query cache for the stream.
    #[cfg(windows)]
    pub const fn new() -> Self {
        Self(None)
    }

    /// Creates a stub query cache on non-Windows hosts.
    #[cfg(not(windows))]
    pub const fn new() -> Self {
        Self
    }
}

/// Waits for the GPU to finish what this thread has drawn (a D3D11 event query behind the draws),
/// so the present that follows is all that is left before the picture can be shown. Returns how
/// long that took, None when it could not be asked or took longer than `limit`.
///
/// # Safety
/// `renderer` is the live renderer of this thread.
#[cfg(windows)]
pub unsafe fn finish_drawing(
    renderer: *mut sdl3_sys::everything::SDL_Renderer,
    limit: std::time::Duration,
    cache: &mut DrawQuery,
) -> Option<std::time::Duration> {
    use sdl3_sys::everything::{
        SDL_DelayNS, SDL_FlushRenderer, SDL_PROP_RENDERER_D3D11_DEVICE_POINTER,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11Device,
    };
    use windows::core::Interface;
    // SAFETY: caller guarantees `renderer` is a live D3D11 renderer on the calling thread.
    unsafe {
        let device_ptr = crate::render_device::live_renderer_pointer(
            renderer,
            SDL_PROP_RENDERER_D3D11_DEVICE_POINTER,
        );
        let device = ID3D11Device::from_raw_borrowed(&device_ptr)?;
        // SDL's own draws reach the context first.
        if !SDL_FlushRenderer(renderer) {
            return None;
        }
        let key = device_ptr as usize;
        if !cache
            .0
            .as_ref()
            .is_some_and(|(cached_dev, _)| *cached_dev == key)
        {
            cache.0 = None;
            let mut created = None;
            device
                .CreateQuery(
                    &D3D11_QUERY_DESC {
                        Query: D3D11_QUERY_EVENT,
                        MiscFlags: 0,
                    },
                    Some(&mut created),
                )
                .ok()?;
            cache.0 = Some((key, created?));
        }
        let query = cache.0.as_ref()?.1.clone();
        let context = device.GetImmediateContext().ok()?;
        let begun = std::time::Instant::now();
        context.End(&query);
        context.Flush();
        // An event query's data is a BOOL, true once everything before it is done; until then the
        // call succeeds (S_FALSE) and leaves it alone. DONOTFLUSH avoids re-flushing on every poll,
        // and yielding keeps the shared multithreaded immediate-context lock free for the decode thread.
        let mut done = 0i32;
        let mut polls = 0u32;
        loop {
            if context
                .GetData(
                    &query,
                    Some(std::ptr::from_mut(&mut done).cast()),
                    std::mem::size_of::<i32>() as u32,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                )
                .is_err()
            {
                cache.0 = None;
                return None;
            }
            if done != 0 {
                return Some(begun.elapsed());
            }
            let elapsed = begun.elapsed();
            if elapsed >= limit {
                return None;
            }
            polls += 1;
            if polls < 4 {
                std::thread::yield_now();
            } else {
                let remaining_ns = limit.saturating_sub(elapsed).as_nanos().min(250_000) as u64;
                if remaining_ns > 0 {
                    SDL_DelayNS(remaining_ns);
                }
            }
        }
    }
}

/// Only Windows reads the scan line, so only there is the drawing waited for.
///
/// # Safety
/// Nothing to uphold here; the signature is the Windows one's.
#[cfg(not(windows))]
pub unsafe fn finish_drawing(
    _renderer: *mut sdl3_sys::everything::SDL_Renderer,
    _limit: std::time::Duration,
    _cache: &mut DrawQuery,
) -> Option<std::time::Duration> {
    None
}

#[cfg(test)]
mod tests;
