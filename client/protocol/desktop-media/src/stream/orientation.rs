//! iPhone Duo: keeps a stream sideways while the phone is folded and opened.
//!
//! The app asks iOS for landscape once, when a stream starts, and iOS turns the window again as the
//! hand does: closing the phone turned the stream upright, small between two black bars. While the
//! orientation setting is Auto or Landscape (both ways), only landscape is allowed. With Auto, a phone left
//! standing half open may turn, for the picture above the fold with the controller below it.

use std::time::{Duration, Instant};

use nightjar_policy::touch_modes::StreamOrientation;

/// How long the phone stays half open before the window may turn: closing and opening it pass
/// through half open in less.
const STANDING: Duration = Duration::from_millis(1000);

/// Whether the window may turn now.
#[derive(Default)]
pub struct TurnLock {
    free: Option<bool>,
    half_open_since: Option<Instant>,
}

impl TurnLock {
    /// A fixed orientation was requested at launch. Never replace it with a bidirectional lock.
    pub fn for_stream(
        &mut self,
        orientation: StreamOrientation,
        half_open: bool,
        now: Instant,
    ) -> Option<bool> {
        match orientation {
            StreamOrientation::Auto => self.step(half_open, now),
            StreamOrientation::LandscapeFlip => self.step(false, now),
            StreamOrientation::Landscape
            | StreamOrientation::ReverseLandscape
            | StreamOrientation::Portrait
            | StreamOrientation::Rotate => None,
        }
    }

    /// Once a pass, with whether the phone is half open: the new answer when it changed, and the
    /// first one. A stream that starts on a phone standing half open may turn at once.
    fn step(&mut self, half_open: bool, now: Instant) -> Option<bool> {
        if half_open {
            self.half_open_since.get_or_insert(now);
        } else {
            self.half_open_since = None;
        }
        let stands = self
            .half_open_since
            .is_some_and(|since| now.duration_since(since) >= STANDING);
        let free = half_open && (stands || self.free.is_none_or(|free| free));
        (self.free.replace(free) != Some(free)).then_some(free)
    }

    /// iOS may have turned the window since: the next [`Self::step`] answers again.
    pub fn forget(&mut self) {
        self.free = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_automatic_and_both_landscapes_follow_the_fold() {
        use StreamOrientation::*;
        let now = Instant::now();
        for mode in [Landscape, ReverseLandscape, Portrait, Rotate] {
            let mut lock = TurnLock::default();
            assert_eq!(lock.for_stream(mode, false, now), None);
            assert_eq!(lock.for_stream(mode, true, now), None);
        }
        assert_eq!(TurnLock::default().for_stream(Auto, true, now), Some(true));
        assert_eq!(
            TurnLock::default().for_stream(LandscapeFlip, true, now),
            Some(false)
        );
    }

    #[test]
    fn closing_the_phone_never_lets_the_window_turn() {
        let (mut lock, start) = (TurnLock::default(), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(lock.step(false, at(0)), Some(false));
        assert_eq!(lock.step(true, at(100)), None);
        assert_eq!(lock.step(true, at(900)), None);
        assert_eq!(lock.step(false, at(950)), None);
        assert_eq!(
            lock.step(true, at(1000)),
            None,
            "opened again: the wait starts over"
        );
        assert_eq!(lock.step(true, at(1900)), None);
    }

    #[test]
    fn a_phone_left_standing_half_open_may_turn_until_it_is_moved() {
        let (mut lock, start) = (TurnLock::default(), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(lock.step(false, at(0)), Some(false));
        assert_eq!(lock.step(true, at(100)), None);
        assert_eq!(lock.step(true, at(1100)), Some(true));
        assert_eq!(lock.step(true, at(5000)), None);
        assert_eq!(lock.step(false, at(5100)), Some(false));
    }

    #[test]
    fn a_stream_started_half_open_may_turn_at_once() {
        let mut lock = TurnLock::default();
        assert_eq!(lock.step(true, Instant::now()), Some(true));
    }
}
