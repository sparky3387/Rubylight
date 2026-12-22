//! Pure gap-filling scheduler for opt-in Wi-Fi radio keep-awake datagrams.
//!
//! Emits at most one tiny sentinel (`rubylight_protocol::wifi_keepawake::DATAGRAM`) when the
//! video UDP socket has been quiet for at least the active interval since the last real video
//! send or keep-awake send. Stays completely dormant when disabled (`interval_ms == 0`) or
//! before the first real video packet has left for a peer, so high-bitrate streams send zero
//! extra packets and startup timeouts are never triggered prematurely.

use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

use rubylight_protocol::wifi_keepawake;

/// Per-stream gap-fill state held by the video or PyroWave transport thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct GapKeepAwake {
    last_activity: Option<Instant>,
    last_peer: Option<SocketAddr>,
}

impl GapKeepAwake {
    /// Effective gap-fill interval for `interval_ms`, or `None` when disabled.
    #[inline]
    pub fn interval(interval_ms: u16) -> Option<Duration> {
        let clamped = wifi_keepawake::clamp_interval_ms(u32::from(interval_ms));
        (clamped > 0).then(|| Duration::from_millis(u64::from(clamped)))
    }

    /// Records that real video traffic left for `peer` at `at`, resetting the silence timer.
    #[inline]
    pub fn note_send(&mut self, at: Instant, peer: SocketAddr) {
        self.last_activity = Some(at);
        self.last_peer = Some(peer);
    }

    /// Peer of the most recent real video send, if any.
    #[inline]
    pub fn last_peer(&self) -> Option<SocketAddr> {
        self.last_peer
    }

    /// Next deadline at which a keep-awake datagram is due, or `None` when disabled, before
    /// the first real video packet has been sent, or while `target` is unavailable (e.g. mid-roam).
    #[inline]
    pub fn next_due(&self, interval_ms: u16, target: Option<SocketAddr>) -> Option<Instant> {
        let interval = Self::interval(interval_ms)?;
        let last = self.last_activity?;
        target?;
        Some(last + interval)
    }

    /// Returns `target` when a keep-awake datagram is due at `now`, advancing `last_activity`
    /// to `now` so the next tick schedules cleanly without bursts after stalls.
    ///
    /// Pass `target = None` while a roam awaits the client's new video ping so keep-awake pauses
    /// instead of leaking datagrams to the stale address.
    #[inline]
    pub fn due(
        &mut self,
        now: Instant,
        interval_ms: u16,
        target: Option<SocketAddr>,
    ) -> Option<SocketAddr> {
        let due_at = self.next_due(interval_ms, target)?;
        if now < due_at {
            return None;
        }
        let peer = target?;
        self.last_activity = Some(now);
        self.last_peer = Some(peer);
        Some(peer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddrV4};

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    }

    #[test]
    fn dormant_when_off_or_before_first_video_send() {
        let mut ka = GapKeepAwake::default();
        let t0 = Instant::now();
        // No real video sent yet -> never schedules, even when enabled and peer is known.
        assert_eq!(ka.next_due(2, Some(peer(5000))), None);
        assert_eq!(
            ka.due(t0 + Duration::from_millis(50), 2, Some(peer(5000))),
            None
        );

        // After first real video send, still dormant while interval_ms == 0.
        ka.note_send(t0, peer(5000));
        assert_eq!(ka.next_due(0, Some(peer(5000))), None);
        assert_eq!(
            ka.due(t0 + Duration::from_millis(50), 0, Some(peer(5000))),
            None
        );
    }

    #[test]
    fn emits_only_after_quiet_gap_and_resets_on_real_video() {
        let mut ka = GapKeepAwake::default();
        let t0 = Instant::now();
        ka.note_send(t0, peer(5000));
        let p = ka.last_peer();

        // 1 ms later: not due yet.
        assert_eq!(ka.next_due(2, p), Some(t0 + Duration::from_millis(2)));
        assert_eq!(ka.due(t0 + Duration::from_millis(1), 2, p), None);

        // Real video packet arrives at +1.5 ms -> resets deadline to +3.5 ms.
        let t1 = t0 + Duration::from_micros(1500);
        ka.note_send(t1, peer(5000));
        assert_eq!(ka.due(t0 + Duration::from_millis(2), 2, p), None);

        // Quiet through +3.5 ms -> fires once and advances to +5.5 ms.
        let t2 = t1 + Duration::from_millis(2);
        assert_eq!(ka.due(t2, 2, p), Some(peer(5000)));
        assert_eq!(ka.due(t2 + Duration::from_millis(1), 2, p), None);
        assert_eq!(ka.next_due(2, p), Some(t2 + Duration::from_millis(2)));
    }

    #[test]
    fn follows_roamed_live_peer_pauses_without_target_and_does_not_burst() {
        let mut ka = GapKeepAwake::default();
        let t0 = Instant::now();
        ka.note_send(t0, peer(5000));

        // Mid-roam (`target = None`): pauses instead of sending to stale address.
        let t_roam = t0 + Duration::from_millis(10);
        assert_eq!(ka.next_due(2, None), None);
        assert_eq!(ka.due(t_roam, 2, None), None);

        // After a 100 ms stall, fires once for the roamed peer and next due is now + 2 ms.
        let t_late = t0 + Duration::from_millis(100);
        assert_eq!(ka.due(t_late, 2, Some(peer(6000))), Some(peer(6000)));
        assert_eq!(
            ka.next_due(2, Some(peer(6000))),
            Some(t_late + Duration::from_millis(2))
        );
        assert_eq!(
            ka.due(t_late + Duration::from_millis(1), 2, Some(peer(6000))),
            None
        );
        assert_eq!(
            ka.due(t_late + Duration::from_millis(2), 2, Some(peer(6000))),
            Some(peer(6000))
        );
    }

    #[test]
    fn clamps_extreme_intervals_safely() {
        assert_eq!(GapKeepAwake::interval(0), None);
        assert_eq!(GapKeepAwake::interval(1), Some(Duration::from_millis(2)));
        assert_eq!(GapKeepAwake::interval(2), Some(Duration::from_millis(2)));
        assert_eq!(GapKeepAwake::interval(50), Some(Duration::from_millis(10)));
    }
}
