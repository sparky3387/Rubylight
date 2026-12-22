//! Leasing: one display per id shared by every stream on it, joining one
//! created at another mode, raising its refresh, and turning it with a stream.
use super::*;

pub(in crate::display) type DisplayLease = std::sync::Arc<std::sync::Mutex<VirtualDisplay>>;
/// The displays streams lease, by id; a shared display has one entry for all.
pub(super) type Leases<D> =
    std::collections::BTreeMap<String, std::sync::Weak<std::sync::Mutex<D>>>;
pub(super) struct LeaseRegistry<D> {
    displays: std::sync::Mutex<Leases<D>>,
    /// Per-ID creation locks so creating one virtual display never stalls
    /// creation, joining, or lookup of another display ID.
    creating:
        std::sync::Mutex<std::collections::BTreeMap<String, std::sync::Weak<std::sync::Mutex<()>>>>,
}
impl<D: SharedDisplay> LeaseRegistry<D> {
    pub(super) const fn new() -> Self {
        Self {
            displays: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            creating: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }
    fn creating_slot(&self, id: &str) -> std::sync::Arc<std::sync::Mutex<()>> {
        let mut slots = crate::lock_unpoisoned(&self.creating);
        slots.retain(|_, slot| slot.strong_count() != 0);
        if let Some(slot) = slots.get(id).and_then(std::sync::Weak::upgrade) {
            return slot;
        }
        let slot = std::sync::Arc::new(std::sync::Mutex::new(()));
        slots.insert(id.to_owned(), std::sync::Arc::downgrade(&slot));
        slot
    }
    pub(super) fn lease_or_join(
        &self,
        id: &str,
        joins: bool,
        requested: Timing,
        create: impl FnOnce() -> Result<D>,
    ) -> Result<(std::sync::Arc<std::sync::Mutex<D>>, Option<u32>, bool)> {
        let slot = self.creating_slot(id);
        let _creating = crate::lock_unpoisoned(&slot);
        let existing = {
            let mut displays = crate::lock_unpoisoned(&self.displays);
            displays.retain(|_, lease| lease.strong_count() != 0);
            displays.get(id).and_then(std::sync::Weak::upgrade)
        };
        if let Some(display) = existing {
            if joins {
                return Ok((display, None, true));
            }
            let (created, current) = crate::lock_unpoisoned(&display).modes();
            let needed = join(created, current, requested)?;
            return Ok((display, needed, true));
        }
        let created = create()?;
        let display = std::sync::Arc::new(std::sync::Mutex::new(created));
        let mut displays = crate::lock_unpoisoned(&self.displays);
        displays.insert(id.into(), std::sync::Arc::downgrade(&display));
        Ok((display, None, false))
    }
    pub(super) fn joinable_mode(&self, id: &str) -> Option<Timing> {
        let display = {
            let displays = crate::lock_unpoisoned(&self.displays);
            displays.get(id)?.upgrade()?
        };
        let (_, current) = crate::lock_unpoisoned(&display).modes();
        Some(current)
    }
}
static REGISTRY: LeaseRegistry<VirtualDisplay> = LeaseRegistry::new();
/// The display `id` for a stream at this mode, the refresh (millihertz)
/// it still has to be raised to when the stream joins a slower shared one
/// ([`joined_monitor`] does that once the display is on), and whether this
/// stream attached to an already-live shared display (`attached_existing`).
pub(in crate::display) fn display_lease(
    id: &str,
    width: u32,
    height: u32,
    fps: u32,
    options: &VirtualOptions,
) -> Result<(DisplayLease, Option<u32>, bool)> {
    // A display dropped under the lock, by a failed creation or a refused join
    // that held the last stream's lease, puts the scales back elsewhere.
    crate::display_recovery::while_leasing(|| {
        REGISTRY.lease_or_join(id, options.joins, (width, height, fps), || {
            VirtualDisplay::create_options(id, width, height, fps, options.clone())
        })
    })
}
/// A stream's lease: one that `joins` takes the live display as it is, any other
/// attaches to a live shared display (raising its refresh when needed) or creates
/// a new one. Returns `(display, needed_refresh_millihz, attached_existing)`.
#[cfg(test)]
pub(super) fn lease_or_join<D: SharedDisplay>(
    displays: &mut Leases<D>,
    id: &str,
    joins: bool,
    requested: Timing,
    create: impl FnOnce() -> Result<D>,
) -> Result<(std::sync::Arc<std::sync::Mutex<D>>, Option<u32>, bool)> {
    if joins && let Some((display, _)) = joined_lease(displays, id) {
        return Ok((display, None, true));
    }
    lease(displays, id, requested, create)
}
/// The mode the live display `id` runs at, for a stream that joins it; None
/// when no stream holds it any more and the stream has to make its own.
pub fn joinable_mode(id: &str) -> Option<Timing> {
    crate::display_recovery::while_leasing(|| REGISTRY.joinable_mode(id))
}
/// A stream beside a running game takes that game's display as it is: at the
/// mode it runs at now, whatever size the stream has (the encoder scales) and
/// with no refresh to raise, which would retime the display under the game.
#[cfg(test)]
pub(super) fn joined_lease<D: SharedDisplay>(
    displays: &Leases<D>,
    id: &str,
) -> Option<(std::sync::Arc<std::sync::Mutex<D>>, Timing)> {
    let display = displays.get(id)?.upgrade()?;
    let (_, current) = crate::lock_unpoisoned(&display).modes();
    Some((display, current))
}
/// What leasing, joining and raising a virtual display need of it, so that
/// tests can stand in for the driver and Windows.
pub(in crate::display) trait SharedDisplay {
    /// The mode it was created with, and the one the host sets on it now.
    fn modes(&self) -> (Timing, Timing);
    /// The mode the host sets on it from now on.
    fn set_mode(&mut self, mode: Timing);
    /// Have the driver offer that mode; false, logged, when the driver refused.
    fn offer_mode(&self) -> bool;
    /// The modes the driver lists for it: the one it was created with, and
    /// those it offered since (its list is a union).
    fn offered(&mut self) -> &mut Vec<Timing>;
    /// The refreshes (whole hertz) Windows lists now at that mode's size.
    fn listed_rates(&self) -> Vec<u32>;
    /// Set that mode in Windows; whether Windows shows it.
    fn apply(&self, stage: &str) -> bool;
    /// Set that mode in Windows using exact refresh matching (e.g. fractional
    /// refinement `120.00 -> 119.88` or returning `119.88 -> 120.00`).
    fn apply_exact(&self, stage: &str) -> bool {
        self.apply(stage)
    }
    /// That mode's size, when Windows showed it after it was last set.
    fn applied_size(&self) -> Option<(u32, u32)>;
    /// Its monitor, switched back on when Windows left it off.
    fn switch_on(&mut self) -> Result<Monitor>;
}
impl SharedDisplay for VirtualDisplay {
    fn modes(&self) -> (Timing, Timing) {
        (self.created, self.mode)
    }
    fn set_mode(&mut self, mode: Timing) {
        self.mode = mode;
    }
    fn offer_mode(&self) -> bool {
        match self.driver.update_modes(self.id, self.mode) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(output = %self.name, error = %format!("{error:#}"), mode = %format_timing(self.mode), "the display driver did not offer the mode");
                false
            }
        }
    }
    fn offered(&mut self) -> &mut Vec<Timing> {
        &mut self.offered
    }
    fn listed_rates(&self) -> Vec<u32> {
        offered_rates(&supported_modes(&self.name), self.mode.0, self.mode.1)
    }
    fn apply(&self, stage: &str) -> bool {
        self.apply_mode(stage)
    }
    fn apply_exact(&self, stage: &str) -> bool {
        self.apply_mode_exact(stage)
    }
    fn applied_size(&self) -> Option<(u32, u32)> {
        VirtualDisplay::applied_size(self)
    }
    fn switch_on(&mut self) -> Result<Monitor> {
        let monitor = self.current_monitor()?;
        take_name(&mut self.name, &mut self.generation, &monitor.display_name);
        Ok(monitor)
    }
}
/// Take the name Windows gave a display it switched back on. A new name is a
/// new generation, as after a heartbeat switched it on: the guards of the
/// streams on it, a paused one too, reapply their layout and capture there.
/// A guard made after this reads the new generation, so it recovers nothing.
pub(super) fn take_name(name: &mut String, generation: &mut u64, listed: &str) {
    if name != listed {
        *name = listed.into();
        *generation = generation.wrapping_add(1);
    }
}
#[cfg(test)]
pub(super) fn lease<D: SharedDisplay>(
    displays: &mut Leases<D>,
    id: &str,
    requested: Timing,
    create: impl FnOnce() -> Result<D>,
) -> Result<(std::sync::Arc<std::sync::Mutex<D>>, Option<u32>, bool)> {
    displays.retain(|_, lease| lease.strong_count() != 0);
    if let Some(display) = displays.get(id).and_then(std::sync::Weak::upgrade) {
        let (created, current) = crate::lock_unpoisoned(&display).modes();
        let needed = join(created, current, requested)?;
        return Ok((display, needed, true));
    }
    let display = std::sync::Arc::new(std::sync::Mutex::new(create()?));
    displays.insert(id.into(), std::sync::Arc::downgrade(&display));
    Ok((display, None, false))
}
/// The monitor of a leased display, switched back on first (a paused shared
/// display can be off), then raised to `needed`, the refresh a joining stream
/// asks for above the display's ([`display_lease`]). If Windows refuses the
/// requested rate (common when a VRR client asks for 1000 Hz), [`raise`] tries
/// the fastest listed refresh above the current mode and otherwise keeps the
/// shared display's existing mode so the stream can still start cleanly.
pub(in crate::display) fn joined_monitor(
    display: &mut impl SharedDisplay,
    needed: Option<u32>,
) -> Result<Monitor> {
    let monitor = display.switch_on()?;
    if let Some(rate) = needed {
        let (_, before) = display.modes();
        match raise(display, rate) {
            Some(actual) => {
                tracing::info!(
                    from = %format_timing(before),
                    requested_millihz = rate,
                    to_millihz = actual,
                    "a joining stream raised the shared virtual display's refresh"
                );
            }
            None => {
                tracing::warn!(
                    from = %format_timing(before),
                    requested_millihz = rate,
                    "Windows refused raising the shared virtual display's refresh; streaming at its current mode"
                );
            }
        }
    }
    Ok(monitor)
}
/// Record `mode` as offered on the driver, pruning any previously offered higher
/// rates at the same resolution to mirror `rubylight_vdisplay_proto::modes::union_history`.
pub(super) fn record_offered(display: &mut impl SharedDisplay, mode: Timing) {
    let offered = display.offered();
    offered.retain(|&(w, h, r)| (w, h) != (mode.0, mode.1) || r <= mode.2);
    if !offered.contains(&mode) {
        offered.push(mode);
    }
}
/// Raise a leased display's refresh in place for a stream that asks for more
/// than its launch did, keeping the display and what runs on it ([`raise`]).
/// A shared display too: a faster refresh serves the streams on it.
pub(in crate::display) fn raise_lease(
    display: &std::sync::Mutex<impl SharedDisplay>,
    rate: u32,
) -> Option<u32> {
    raise(&mut *crate::lock_unpoisoned(display), rate)
}
/// Retime a leased virtual display in place to `rate` (millihertz), allowing
/// downward fractional refinements (`120.00 -> 119.88`, `60.00 -> 59.94`) only
/// when this lease is the sole owner of the display. When another stream shares
/// the lease, falls back to monotonic [`raise_lease`] so the other stream is
/// never slowed down. Serializes ownership with [`REGISTRY`] before locking the
/// display so a concurrent join waits for the retime to finish.
pub(in crate::display) fn retime_lease_exclusive(display: &DisplayLease, rate: u32) -> Option<u32> {
    let displays = crate::lock_unpoisoned(&REGISTRY.displays);
    if std::sync::Arc::strong_count(display) > 1 {
        drop(displays);
        return raise_lease(display, rate);
    }
    let mut locked = crate::lock_unpoisoned(display);
    drop(displays);
    retime(&mut *locked, rate)
}
/// Retime an exclusively owned display in place to `rate` (millihertz): no-op
/// when already within exact tolerance, delegates upward moves to [`raise`],
/// and offers + applies exact downward moves with full driver rollback on
/// refusal.
pub(super) fn retime(display: &mut impl SharedDisplay, rate: u32) -> Option<u32> {
    let (_, previous) = display.modes();
    if timing_matches_exact(previous, (previous.0, previous.1, rate)) {
        return Some(previous.2);
    }
    if rate > previous.2 {
        return raise(display, rate);
    }
    display.set_mode((previous.0, previous.1, rate));
    let (listed, _) = offer_listed(display, None);
    if listed && display.apply_exact("stream request") {
        return Some(rate);
    }
    display.set_mode(previous);
    let _ = offer_listed(display, None);
    display.apply_exact("stream retime refused");
    None
}
/// Raise the refresh in place toward `rate`: the refresh (millihertz)
/// the display has now, or None when Windows refused every rate above the
/// current mode. When the exact rate is unlisted or refused (for example a VRR
/// stream asking for 1000 Hz on a resolution where Windows caps lower), tries
/// the fastest listed refreshes above `previous` before putting `previous` back.
fn raise(display: &mut impl SharedDisplay, rate: u32) -> Option<u32> {
    let (_, previous) = display.modes();
    if rate <= previous.2 {
        return Some(previous.2);
    }
    // Leaving a fractional mode for an integer one (e.g. 119.88 -> 120.00) must
    // use exact matching so Windows actually commits the integer timing.
    let exact = !previous.2.is_multiple_of(1000);
    display.set_mode((previous.0, previous.1, rate));
    let (listed, listed_hz) = offer_listed(display, None);
    if listed
        && (if exact {
            display.apply_exact("stream request")
        } else {
            display.apply("stream request")
        })
    {
        return Some(rate);
    }
    let mut fallbacks: Vec<u32> = listed_hz
        .into_iter()
        .filter_map(|hz| hz.checked_mul(1000))
        .filter(|&mhz| mhz > previous.2 && mhz < rate)
        .collect();
    fallbacks.sort_unstable_by(|a, b| b.cmp(a));
    fallbacks.dedup();
    for candidate in fallbacks {
        display.set_mode((previous.0, previous.1, candidate));
        let applied = if exact {
            display.apply_exact("stream request")
        } else {
            display.apply("stream request")
        };
        if applied {
            return Some(candidate);
        }
    }
    display.set_mode(previous);
    if exact {
        display.apply_exact("stream raise refused");
    } else {
        display.apply("stream raise refused");
    }
    None
}
/// Give the display another size at its refresh in place, for a stream that
/// turned between portrait and landscape: whether Windows shows that size,
/// at that refresh or a slower one it lists ([`fallback_rate`](super::super::modes::fallback_rate)). Windows can
/// list the size already (the driver's standard sizes, or an earlier turn) at
/// other refreshes, so the turn waits for its refresh or for the list Windows
/// shows at that size to change: the driver lists a size's refreshes at once.
/// Either way it is set then, and a slower listed refresh serves it. When
/// Windows does not show the size, the display goes back to its previous mode.
pub(super) fn reshape(display: &mut impl SharedDisplay, width: u32, height: u32) -> bool {
    let (_, previous) = display.modes();
    display.set_mode((width, height, previous.2));
    let before = display.listed_rates();
    offer_listed(display, Some(&before));
    display.apply("stream turned");
    if display.applied_size() == Some((width, height)) {
        return true;
    }
    display.set_mode(previous);
    display.apply("stream turn refused");
    false
}
/// Have the driver offer the display's mode on the live display, and wait
/// until Windows lists it at its refresh, or for a turn until the refreshes
/// Windows lists at its size differ from `turn_from`: the driver publishes
/// the new list after it answers (16 ms later in the S1a run), and Windows
/// refuses a mode it does not list yet (DISP_CHANGE_BADMODE). A mode already
/// listed costs one look. A driver that refused, or that offered the mode
/// before ([`SharedDisplay::offered`]), is not waited for: Windows' list does
/// not change then, and a turn back to a size Windows filters that refresh at
/// would stall every time. False, with why, when Windows does not list it.
fn offer_listed(display: &mut impl SharedDisplay, turn_from: Option<&[u32]>) -> (bool, Vec<u32>) {
    let (_, mode) = display.modes();
    let repeated = display.offered().contains(&mode);
    let accepted = display.offer_mode();
    if accepted {
        record_offered(display, mode);
    }
    let display = &*display;
    let turn = turn_from.is_some();
    let last_rates = std::cell::RefCell::new(Vec::new());
    let listed = || {
        let rates = display.listed_rates();
        let matched = lists_rate(&rates, mode.2)
            || turn_from.is_some_and(|before| !rates.is_empty() && rates != before);
        *last_rates.borrow_mut() = rates;
        matched
    };
    if !accepted || repeated {
        let ok = listed();
        return (ok, last_rates.into_inner());
    }
    let started = Instant::now();
    match wait_listed(listed, MODE_LIST_WAIT) {
        Some(1) => (true, last_rates.into_inner()),
        Some(polls) => {
            tracing::info!(
                mode = %format_timing(mode),
                turn,
                polls,
                waited_ms = started.elapsed().as_millis() as u64,
                "Windows listed the mode the display driver offers"
            );
            (true, last_rates.into_inner())
        }
        None => {
            let listed_hz = last_rates.into_inner();
            let message = if turn {
                "Windows does not list the mode the display driver was asked to offer; the turn takes a refresh Windows lists at that size"
            } else {
                "Windows does not list the mode the display driver was asked to offer; the display keeps its mode"
            };
            tracing::warn!(
                mode = %format_timing(mode),
                turn,
                waited_ms = started.elapsed().as_millis() as u64,
                ?listed_hz,
                "{message}"
            );
            (false, listed_hz)
        }
    }
}
/// A stream joins an already-live shared virtual display at any requested
/// resolution: the display keeps its active size for existing streams while
/// each stream's encoder scales to its own requested resolution (issue #188),
/// just as on a shared physical display. Any refresh at least the stream's
/// serves it, since capture and encode are paced per stream; a stream that
/// asks for a higher refresh returns the rate to raise the display to in place.
pub(super) fn join(_created: Timing, current: Timing, requested: Timing) -> Result<Option<u32>> {
    let (_width, _height, rate) = requested;
    Ok((rate > current.2).then_some(rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyDisplay(Timing);
    impl SharedDisplay for DummyDisplay {
        fn modes(&self) -> (Timing, Timing) {
            (self.0, self.0)
        }
        fn set_mode(&mut self, mode: Timing) {
            self.0 = mode;
        }
        fn offer_mode(&self) -> bool {
            true
        }
        fn offered(&mut self) -> &mut Vec<Timing> {
            unreachable!("not used in lease registry tests")
        }
        fn listed_rates(&self) -> Vec<u32> {
            vec![self.0.2 / 1000]
        }
        fn apply(&self, _: &str) -> bool {
            true
        }
        fn applied_size(&self) -> Option<(u32, u32)> {
            Some((self.0.0, self.0.1))
        }
        fn switch_on(&mut self) -> Result<Monitor> {
            unreachable!("not used in lease registry tests")
        }
    }

    #[test]
    fn creating_one_display_id_does_not_block_other_ids_or_joinable_mode() {
        let registry = std::sync::Arc::new(LeaseRegistry::<DummyDisplay>::new());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mode_a = (1920, 1080, 60_000);
        let mode_b = (2560, 1440, 120_000);

        let reg_a = std::sync::Arc::clone(&registry);
        let first = std::thread::spawn(move || {
            reg_a.lease_or_join("client-a", false, mode_a, || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(DummyDisplay(mode_a))
            })
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();

        // Different display IDs and joinable_mode queries proceed without waiting on client-a.
        assert_eq!(registry.joinable_mode("client-a"), None);
        let (b_lease, _, b_attached) = registry
            .lease_or_join("client-b", false, mode_b, || Ok(DummyDisplay(mode_b)))
            .unwrap();
        assert!(!b_attached);
        assert_eq!(registry.joinable_mode("client-b"), Some(mode_b));

        // Same display ID shares the in-flight creation once it finishes.
        let reg_a2 = std::sync::Arc::clone(&registry);
        let second = std::thread::spawn(move || {
            reg_a2.lease_or_join("client-a", false, mode_a, || {
                panic!("second caller for client-a must join the created display")
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(25));
        release_tx.send(()).unwrap();

        let (a1, _, a1_attached) = first.join().unwrap().unwrap();
        let (a2, _, a2_attached) = second.join().unwrap().unwrap();
        assert!(!a1_attached);
        assert!(a2_attached);
        assert!(std::sync::Arc::ptr_eq(&a1, &a2));
        drop(b_lease);
    }
}
