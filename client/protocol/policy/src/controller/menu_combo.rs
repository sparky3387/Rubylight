//! The Control Center combo while the Control Center is open: the chosen buttons held together close the
//! menu, as they opened it, without the menu acting on the buttons pressed on the way.
//!
//! With a combo set, a press of one of its buttons waits while only combo buttons are held: let go
//! alone it is pressed and let go then (`Replay`), so the menu still gets it; held with another of
//! the combo's buttons it does nothing, and the combo's last button closes the menu. A button
//! outside the combo passes as before, and with no combo (Unset) every button passes.
//! Masks are in the caller's bit space (Android's `button` flags, desktop's `1 << SDL_GamepadButton`).

/// What the menu does with one button change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The menu takes the button as it always has.
    Pass,
    /// The menu ignores the button: it is part of a combo, or the release of a press it ignored.
    Swallow,
    /// A combo button held back on its press was let go alone: press and release it now.
    Replay,
    /// The combo is complete: close the menu.
    Close,
}

/// The menu's view of the held buttons, from the menu opening until it closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gate {
    held: u32,
    /// Buttons whose press the menu did not see, so their release is not its either.
    swallowed: u32,
    /// Combo buttons held back on their press, run on release unless another joined them.
    deferred: u32,
    /// Two of the combo's buttons have been down together since the buttons were last all up.
    chorded: bool,
}

impl Gate {
    /// The gate as four ints for a caller that keeps it across JNI (Android's Control Center).
    pub fn pack(&self) -> [u32; 4] {
        [
            self.held,
            self.swallowed,
            self.deferred,
            u32::from(self.chorded),
        ]
    }

    /// The gate [`Self::pack`] gave.
    pub fn unpack(raw: [u32; 4]) -> Self {
        Self {
            held: raw[0],
            swallowed: raw[1],
            deferred: raw[2],
            chorded: raw[3] != 0,
        }
    }

    /// Whether the menu did not see `bit`'s press (its key repeats are not the menu's either).
    pub fn swallows(&self, bit: u32) -> bool {
        self.swallowed & bit != 0
    }

    /// One button (`bit`) going down or up, with the chosen combo's mask (0: Unset).
    pub fn step(&mut self, bit: u32, down: bool, combo: u32) -> Step {
        if down {
            self.held |= bit;
            if combo == 0 {
                return Step::Pass;
            }
            if self.held == combo {
                self.swallowed |= self.held;
                self.deferred = 0;
                return Step::Close;
            }
            if bit & combo != 0 && self.held & !combo == 0 {
                if (self.held & combo).count_ones() > 1 {
                    self.chorded = true;
                }
                self.swallowed |= bit;
                self.deferred |= bit;
                return Step::Swallow;
            }
            Step::Pass
        } else {
            // With a combo set, a release the gate never saw pressed is the end of the chord that
            // opened the menu, not the menu's.
            if combo != 0 && self.held & bit == 0 {
                return Step::Swallow;
            }
            self.held &= !bit;
            let step = if self.deferred & bit != 0 && !self.chorded {
                Step::Replay
            } else if self.swallowed & bit != 0 {
                Step::Swallow
            } else {
                Step::Pass
            };
            self.deferred &= !bit;
            self.swallowed &= !bit;
            if self.held == 0 {
                self.chorded = false;
            }
            step
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad_constants::button::{A, B, BACK, LB, PLAY, RB, X, Y};

    fn run(gate: &mut Gate, combo: u32, presses: &[(u32, bool)]) -> Vec<Step> {
        presses
            .iter()
            .map(|&(bit, down)| gate.step(bit, down, combo))
            .collect()
    }

    #[test]
    fn packing_keeps_the_gate() {
        let mut gate = Gate::default();
        run(&mut gate, LB | RB | A | B, &[(LB, true), (RB, true)]);
        assert_eq!(Gate::unpack(gate.pack()), gate);
        assert!(gate.swallows(LB) && !gate.swallows(A));
    }

    #[test]
    fn unset_passes_every_button() {
        let mut gate = Gate::default();
        let steps = run(
            &mut gate,
            0,
            &[
                (LB, true),
                (RB, true),
                (X, true),
                (Y, true),
                (Y, false),
                (LB, false),
            ],
        );
        assert!(steps.iter().all(|s| *s == Step::Pass), "{steps:?}");
    }

    #[test]
    fn the_combo_closes_the_menu_in_any_order_and_nothing_on_the_way_acts() {
        let combo = PLAY | BACK | LB | RB;
        for order in [
            [PLAY, BACK, LB, RB],
            [LB, RB, PLAY, BACK],
            [BACK, LB, PLAY, RB],
        ] {
            let mut gate = Gate::default();
            let downs: Vec<_> = order.iter().map(|&b| gate.step(b, true, combo)).collect();
            assert_eq!(
                downs,
                [Step::Swallow, Step::Swallow, Step::Swallow, Step::Close],
                "{order:?}"
            );
            let ups: Vec<_> = order.iter().map(|&b| gate.step(b, false, combo)).collect();
            assert!(
                ups.iter().all(|s| *s == Step::Swallow),
                "{order:?}: {ups:?}"
            );
            assert_eq!(gate, Gate::default());
        }
    }

    #[test]
    fn a_combo_button_alone_runs_on_release_and_other_buttons_pass() {
        let combo = PLAY | BACK | LB | RB;
        let mut gate = Gate::default();
        assert_eq!(
            run(&mut gate, combo, &[(BACK, true), (BACK, false)]),
            [Step::Swallow, Step::Replay]
        );
        assert_eq!(
            run(&mut gate, combo, &[(LB, true), (LB, false)]),
            [Step::Swallow, Step::Replay]
        );
        assert_eq!(
            run(
                &mut gate,
                combo,
                &[(X, true), (X, false), (A, true), (A, false)]
            ),
            [Step::Pass; 4]
        );
        // Over a button outside the combo, a combo button is the menu's at once.
        assert_eq!(
            run(
                &mut gate,
                combo,
                &[(A, true), (RB, true), (RB, false), (A, false)]
            ),
            [Step::Pass; 4]
        );
    }

    #[test]
    fn two_combo_buttons_without_finishing_run_nothing() {
        let combo = LB | RB | A | B;
        let mut gate = Gate::default();
        let steps = run(
            &mut gate,
            combo,
            &[(LB, true), (RB, true), (RB, false), (LB, false)],
        );
        assert!(steps.iter().all(|s| *s == Step::Swallow), "{steps:?}");
        assert_eq!(
            run(&mut gate, combo, &[(RB, true), (RB, false)]),
            [Step::Swallow, Step::Replay]
        );
    }

    #[test]
    fn the_buttons_that_opened_the_menu_are_not_its() {
        let combo = LB | RB | A | B;
        let mut gate = Gate::default();
        let steps = run(
            &mut gate,
            combo,
            &[(A, false), (B, false), (LB, false), (RB, false)],
        );
        assert!(steps.iter().all(|s| *s == Step::Swallow), "{steps:?}");
        assert_eq!(
            run(&mut gate, combo, &[(X, true), (X, false)]),
            [Step::Pass, Step::Pass]
        );
    }
}
