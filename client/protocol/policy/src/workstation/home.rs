//! Home navigation for the selected PC. Choosing a page never starts a stream.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Destination {
    #[default]
    Games,
    Work,
}

/// Restore the local choice for this PC only while it offers Work. A missing
/// choice or an unknown capability is represented by false.
pub fn resolve(work_available: bool, last_work: bool) -> Destination {
    if work_available && last_work {
        Destination::Work
    } else {
        Destination::Games
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_requires_both_a_current_offer_and_a_local_choice() {
        assert_eq!(Destination::default(), Destination::Games);
        assert_eq!(resolve(false, false), Destination::Games);
        assert_eq!(resolve(true, false), Destination::Games);
        assert_eq!(resolve(false, true), Destination::Games);
        assert_eq!(resolve(true, true), Destination::Work);
    }
}
