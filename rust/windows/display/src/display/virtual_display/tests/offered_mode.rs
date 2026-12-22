//! Tests for offering non-standard and fractional refresh rates on virtual displays.

use super::super::*;
use std::cell::{Cell, RefCell};

struct MockDisplay {
    created: Timing,
    mode: Timing,
    offered: Vec<Timing>,
    listed: RefCell<Vec<u32>>,
    offers: Cell<u32>,
}

impl lease::SharedDisplay for MockDisplay {
    fn modes(&self) -> (Timing, Timing) {
        (self.created, self.mode)
    }
    fn set_mode(&mut self, mode: Timing) {
        self.mode = mode;
    }
    fn offer_mode(&self) -> bool {
        self.offers.set(self.offers.get() + 1);
        self.listed.borrow_mut().push(self.mode.2 / 1000);
        true
    }
    fn offered(&mut self) -> &mut Vec<Timing> {
        &mut self.offered
    }
    fn listed_rates(&self) -> Vec<u32> {
        self.listed.borrow().clone()
    }
    fn apply(&self, _stage: &str) -> bool {
        true
    }
    fn applied_size(&self) -> Option<(u32, u32)> {
        Some((self.mode.0, self.mode.1))
    }
    fn switch_on(&mut self) -> Result<Monitor> {
        unreachable!()
    }
}

#[test]
fn non_standard_applied_rate_below_advertised_rate_is_offered() {
    // Configured 90 Hz on a 20:9 client whose stream rate advertised 120 Hz:
    // Windows initially lists only [60, 120], so 90 Hz must be offered explicitly.
    let mut display = MockDisplay {
        created: (2400, 1080, 120_000),
        mode: (2400, 1080, 90_000),
        offered: vec![(2400, 1080, 120_000)],
        listed: RefCell::new(vec![60, 120]),
        offers: Cell::new(0),
    };
    assert!(ensure_applied_mode_offered(&mut display));
    assert_eq!(display.offers.get(), 1);
    assert!(display.offered.contains(&(2400, 1080, 90_000)));
    assert!(display.listed.borrow().contains(&90));

    // Standard rate already listed (60 Hz below 120 Hz): no extra offer IOCTL.
    let mut standard = MockDisplay {
        created: (2400, 1080, 120_000),
        mode: (2400, 1080, 60_000),
        offered: vec![(2400, 1080, 120_000)],
        listed: RefCell::new(vec![60, 120]),
        offers: Cell::new(0),
    };
    assert!(ensure_applied_mode_offered(&mut standard));
    assert_eq!(standard.offers.get(), 0);
    assert!(standard.offered.contains(&(2400, 1080, 60_000)));

    // Applied rate equals advertised rate: already in `offered`, no-op.
    let mut matching = MockDisplay {
        created: (2400, 1080, 120_000),
        mode: (2400, 1080, 120_000),
        offered: vec![(2400, 1080, 120_000)],
        listed: RefCell::new(vec![60, 120]),
        offers: Cell::new(0),
    };
    assert!(ensure_applied_mode_offered(&mut matching));
    assert_eq!(matching.offers.get(), 0);

    // Fractional 59.94 / 119.88 Hz must still be offered even when integer
    // [60, 120] is already listed, pruning higher rates from `offered`.
    for (rate, expected_gdi) in [(59_940, 59), (119_880, 119)] {
        let mut fractional = MockDisplay {
            created: (3840, 2160, 120_000),
            mode: (3840, 2160, rate),
            offered: vec![(3840, 2160, 120_000)],
            listed: RefCell::new(vec![60, 120]),
            offers: Cell::new(0),
        };
        assert!(ensure_applied_mode_offered(&mut fractional));
        assert_eq!(fractional.offers.get(), 1);
        assert!(fractional.offered.contains(&(3840, 2160, rate)));
        assert!(!fractional.offered.contains(&(3840, 2160, 120_000)));
        assert!(fractional.listed.borrow().contains(&expected_gdi));
    }
}
