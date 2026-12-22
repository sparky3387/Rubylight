//! Opt-in Wi-Fi radio keep-awake datagrams on the video UDP socket.
//!
//! Aggressive mobile Wi-Fi power savers (such as Scheduled PM) can classify a bursty
//! low-bitrate stream as non-real-time and force 40+ ms sleep cycles even while a
//! low-latency Wi-Fi lock is held. Filling idle gaps on the video UDP socket with a tiny
//! 4-byte sentinel keeps the downlink active without stretching real video frames or
//! adding latency to the default path.
//!
//! The host sends only the short sentinel. The client sends a padded return packet on
//! the same socket. Both are discarded before processing media or learning a peer.
//! Keep-awake requires RTSP opt-in or live activation through Stream Doctor.

/// Serverinfo element advertising Wi-Fi keep-awake support, in decimal version.
pub const SERVERINFO_FIELD: &str = "WifiKeepAwakeVersion";
/// Current serverinfo version for [`SERVERINFO_FIELD`].
pub const SERVERINFO_VERSION: u8 = 1;
/// DESCRIBE attribute advertising Wi-Fi keep-awake support (`a=x-rl-video.wifiKeepAwake:1`).
pub const DESCRIBE_ATTRIBUTE: &str = "x-rl-video.wifiKeepAwake";
/// ANNOUNCE attribute requesting idle-gap keep-awake in milliseconds
/// (`a=x-rl-video[0].wifiKeepAwake:2`). `0` or absent disables it.
pub const ANNOUNCE_ATTRIBUTE: &str = "x-rl-video[0].wifiKeepAwake";

/// Host-to-client sentinel during idle gaps. Older clients also send it on the uplink.
/// Distinct from Moonlight's 4-byte `"PING"` and shorter than the 12-byte RTP header.
pub const DATAGRAM: [u8; 4] = *b"RLKA";

/// Client-to-host sentinel. Zero padding keeps it distinct from the host's printable
/// 16-byte session ping payload, including on hosts that only recognize the short form.
pub const UPLINK_DATAGRAM: [u8; 96] = {
    let mut packet = [0; 96];
    let (tag, _) = packet.split_at_mut(DATAGRAM.len());
    tag.copy_from_slice(&DATAGRAM);
    packet
};

/// Default gap-fill interval in milliseconds (500 pps ceiling during complete silence,
/// 0 pps whenever real video packets arrive more often than every 2 ms).
pub const DEFAULT_INTERVAL_MS: u16 = 2;
/// Uplink interval in milliseconds (about 83 packets/s, 83 kbit/s including UDP/IPv4).
/// On a quiet stream, frequent 4-byte returns can trigger 41 ms radio sleep cycles
/// even with downlink gap filling. Use fewer, control-sized packets instead.
pub const UPLINK_INTERVAL_MS: u16 = 12;
/// Shortest interval a host will honour (bounds packet rate at 500 pps).
pub const MIN_INTERVAL_MS: u16 = 2;
/// Longest interval a host will honour before clamping.
pub const MAX_INTERVAL_MS: u16 = 10;

/// Accept only the two exact wire images. An `RLKA` prefix alone is insufficient.
#[inline]
pub fn is_datagram(datagram: &[u8]) -> bool {
    datagram == DATAGRAM || datagram == UPLINK_DATAGRAM
}

/// Normalises a client-requested interval in milliseconds: `0` keeps keep-awake off, while
/// any nonzero request clamps into [`MIN_INTERVAL_MS`]`..=`[`MAX_INTERVAL_MS`].
#[inline]
pub const fn clamp_interval_ms(raw: u32) -> u16 {
    if raw == 0 {
        0
    } else if raw < MIN_INTERVAL_MS as u32 {
        MIN_INTERVAL_MS
    } else if raw > MAX_INTERVAL_MS as u32 {
        MAX_INTERVAL_MS
    } else {
        raw as u16
    }
}

/// Whether a DESCRIBE attribute value advertises keep-awake support (`>= 1`).
pub fn parse_describe(value: &str) -> bool {
    value
        .trim()
        .parse::<u32>()
        .is_ok_and(|version| version >= u32::from(SERVERINFO_VERSION))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentinel_is_shorter_than_rtp_and_distinct_from_ping() {
        assert_eq!(DATAGRAM.len(), 4);
        assert!(DATAGRAM.len() < 12);
        assert_ne!(&DATAGRAM, b"PING");
        assert!(is_datagram(b"RLKA"));
        assert!(!is_datagram(b"PING"));
        assert!(!is_datagram(b"RLKA!"));
        assert!(!is_datagram(b"RLK"));
        assert!(!is_datagram(b""));
    }

    #[test]
    fn padded_uplink_is_exact_and_legacy_uplinks_still_match() {
        assert_eq!(UPLINK_INTERVAL_MS, 12);
        assert_eq!(UPLINK_DATAGRAM.len(), 96);
        assert_eq!(&UPLINK_DATAGRAM[..4], b"RLKA");
        assert_eq!(&UPLINK_DATAGRAM[4..], &[0; 92]);
        assert!(is_datagram(&UPLINK_DATAGRAM));
        assert!(is_datagram(b"RLKA"));
        assert!(!is_datagram(&UPLINK_DATAGRAM[..20]));
        assert!(!is_datagram(&UPLINK_DATAGRAM[..95]));
        let mut other = UPLINK_DATAGRAM;
        other[95] = 1;
        assert!(!is_datagram(&other));
    }

    #[test]
    fn interval_clamping_keeps_zero_and_bounds_nonzero() {
        assert_eq!(clamp_interval_ms(0), 0);
        assert_eq!(clamp_interval_ms(1), MIN_INTERVAL_MS);
        assert_eq!(clamp_interval_ms(2), 2);
        assert_eq!(clamp_interval_ms(5), 5);
        assert_eq!(clamp_interval_ms(10), 10);
        assert_eq!(clamp_interval_ms(11), MAX_INTERVAL_MS);
        assert_eq!(clamp_interval_ms(u32::MAX), MAX_INTERVAL_MS);
    }

    #[test]
    fn describe_parser_accepts_version_one_or_higher() {
        assert!(parse_describe("1"));
        assert!(parse_describe(" 2 "));
        assert!(!parse_describe("0"));
        assert!(!parse_describe("-1"));
        assert!(!parse_describe(""));
        assert!(!parse_describe("yes"));
    }
}
