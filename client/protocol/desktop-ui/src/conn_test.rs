//! Pure connection-test outcome and launcher callback bridge, decoupled from TCP/UDP socket probing.

use std::sync::mpsc::{Receiver, channel};

use crate::hosts::Waker;

/// What the connectivity test found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every port answered.
    Clear,
    /// At least one did not: streaming over the internet may be blocked.
    Blocked,
    /// The test server could not be reached, so nothing is known.
    Unknown,
}

/// Default fallback worker when no OS connectivity hook is registered (e.g. headless UI tests).
pub(crate) fn default_start(waker: Waker) -> Receiver<Outcome> {
    let (tx, rx) = channel();
    let _ = tx.send(Outcome::Unknown);
    waker();
    rx
}

/// Starts the connectivity test via [`crate::platform_hooks::PlatformHooks::conn_test_start`].
pub fn start(waker: Waker) -> Receiver<Outcome> {
    (crate::platform_hooks::hooks().conn_test_start)(waker)
}
