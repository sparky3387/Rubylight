//! Wire-rate budgeting for Moonlight and PyroWave video streams.
//!
//! Converts between total wire bitrates (video, FEC parity, audio, encryption,
//! and IP/UDP framing) and encoder video bitrates, used by link-rate and
//! congestion control.
use std::time::Duration;

use crate::{packet::VideoPacketizer, rtsp::Negotiated};

#[derive(Clone, Copy)]
pub struct WireBudget {
    pub packet_size: usize,
    /// Negotiated short video frame header, including capture timing when enabled.
    pub header_bytes: usize,
    pub min_fec: usize,
    pub encrypted: bool,
    pub audio_bps: u64,
    /// Records already budget wire bytes; legacy PyroWave budgets image bytes.
    pub pyrowave_records: Option<bool>,
    /// Negotiated GF(2^16) FEC framing (full parity without the 4-block GF(2^8) cliff).
    pub fec_gf16: bool,
}

impl WireBudget {
    pub fn of(stream: &Negotiated) -> Self {
        // Audio plus 4:2 audio FEC, encryption/framing and control traffic.
        // Reserve the negotiated maximum even when audio is muted/quiet.
        let audio_kbps = match stream.audio_codec {
            rubylight_protocol::audio_ext::CODEC_PCM => u64::from(stream.audio_channels) * 768,
            rubylight_protocol::audio_ext::CODEC_AC3 => {
                u64::from(
                    crate::audio_passthrough::Codec::Ac3
                        .bitrate_for_quality(
                            stream.audio_channels,
                            stream.audio_quality,
                            stream.audio_unchunked,
                        )
                        .unwrap_or(640_000),
                ) / 1000
            }
            rubylight_protocol::audio_ext::CODEC_EAC3 => {
                u64::from(
                    crate::audio_passthrough::Codec::Eac3
                        .bitrate_for_quality(
                            stream.audio_channels,
                            stream.audio_quality,
                            stream.audio_unchunked,
                        )
                        .unwrap_or(1_536_000),
                ) / 1000
            }
            _ => u64::from(stream.audio_channels) * if stream.audio_quality { 256 } else { 96 },
        };
        Self {
            packet_size: stream.packet_size,
            header_bytes: crate::pyrowave::frame_header_bytes(stream.capture_timing),
            min_fec: stream.min_fec,
            encrypted: stream.encryption & 2 != 0,
            audio_bps: audio_kbps * 1500 + 500_000,
            pyrowave_records: (stream.codec == 3).then_some(stream.pyrowave_records),
            fec_gf16: stream.fec_gf16,
        }
    }

    fn packetizer(&self, fec: usize) -> VideoPacketizer {
        VideoPacketizer {
            sequence: 0,
            frame: 1,
            iv_counter: 0,
            packet_size: self.packet_size,
            fec_percent: fec,
            min_fec: self.min_fec,
            key: self.encrypted.then_some([0; 16]),
        }
    }

    pub fn video_bps(&self, kbps: u32, fec: usize, period: Duration) -> u64 {
        if let Some(records) = self.pyrowave_records {
            return crate::network_pacing::pyrowave_wire_rate_bps_for_header(
                kbps,
                self.packet_size,
                records,
                period,
                self.header_bytes,
            );
        }
        let packetizer = self.packetizer(fec);
        // IPv6 overhead is a conservative bound for both address families.
        crate::network_pacing::video_wire_rate_bps_for_header(
            &packetizer,
            kbps,
            period,
            true,
            self.fec_gf16,
            0,
            self.header_bytes,
        )
    }

    pub fn encoder_kbps(&self, total_bps: u64, ceiling: u32, fec: usize, period: Duration) -> u32 {
        // Keep 10% video headroom for rate control overshoot/keyframes. Packet
        // rounding, minimum parity, encryption and IP framing all count.
        let video = total_bps.saturating_sub(self.audio_bps) * 9 / 10;
        let top = ceiling.max(1);
        let highest = |mut hi: u32, accept: &dyn Fn(u32) -> bool| {
            let mut lo = 0;
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if accept(mid) {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        if self.pyrowave_records.is_some() || self.fec_gf16 {
            let fits = |kbps: u32| self.video_bps(kbps, fec, period) <= video;
            if fits(top) {
                return top;
            }
            return highest(top, &fits).max(1);
        }
        let period_secs = period.as_secs_f64();
        let slice = self.packet_size.saturating_sub(16).max(1);
        let header = self.header_bytes;
        if self.packet_size > 16 && header < slice && period_secs > 0.0 {
            let secs = period_secs.max(1e-6);
            let wire_packet = self.packet_size
                + 16
                + if self.encrypted { 32 } else { 0 }
                + crate::network_pacing::overhead(true);
            let shards = |kbps: u32| {
                let payload = (f64::from(kbps) * 125. * period_secs).ceil() as usize;
                (payload + header).div_ceil(slice)
            };
            let pkt_fits =
                |p: usize| (p as f64 * wire_packet as f64 * 8. / secs).ceil() as u64 <= video;
            let top_data = shards(top);
            let pkt_cap = top_data.max(4 * 255);
            let mut max_packets_all = ((video as f64) * secs / (wire_packet as f64 * 8.))
                .floor()
                .clamp(0., pkt_cap as f64) as usize;
            while max_packets_all > 0 && !pkt_fits(max_packets_all) {
                max_packets_all -= 1;
            }
            while max_packets_all < pkt_cap && pkt_fits(max_packets_all + 1) {
                max_packets_all += 1;
            }
            let gf8_packets = |data: usize| -> usize {
                if data > 4 * 255 || fec == 0 {
                    data
                } else {
                    let (blocks, pct) = crate::packet::conventional_fec(data, fec, self.min_fec);
                    gf8_layout_packets(data, blocks, pct, self.min_fec)
                }
            };
            if gf8_packets(top_data) <= max_packets_all {
                return top;
            }
            if max_packets_all == 0 {
                return 1;
            }
            let inv_bytes_per_kbps = 1.0 / (125. * period_secs);
            let max_kbps_for_shards = |limit: usize, cap: u32| -> u32 {
                if limit == 0 {
                    return 0;
                }
                let max_payload = limit.saturating_mul(slice).saturating_sub(header);
                let mut k = (max_payload as f64 * inv_bytes_per_kbps)
                    .floor()
                    .clamp(0., f64::from(cap)) as u32;
                while k > 0 && shards(k) > limit {
                    k -= 1;
                }
                while k < cap && shards(k + 1) <= limit {
                    k += 1;
                }
                k
            };
            if fec == 0 {
                return max_kbps_for_shards(max_packets_all, top).max(1);
            }
            let mut upper = max_kbps_for_shards(max_packets_all, top);
            let max_packets = max_packets_all.min(4 * 255);
            while upper > 0 {
                let data = shards(upper);
                if data > 4 * 255 || gf8_packets(data) <= max_packets_all {
                    return upper;
                }
                let Some(limit) = highest_gf8_data_shards(data - 1, fec, self.min_fec, max_packets)
                else {
                    break;
                };
                upper = max_kbps_for_shards(limit, upper - 1);
            }
            return 1;
        }
        let fits = |kbps: u32| self.video_bps(kbps, fec, period) <= video;
        if fits(top) {
            return top;
        }
        if fec == 0 {
            return highest(top, &fits).max(1);
        }
        // GF8 can lose parity at *each* four-block percentage step. Search
        // the monotone data-only cost first. Above 1020 data shards parity
        // is always off, so only a bounded set of layouts can remain.
        let mut upper = highest(top, &|kbps| self.video_bps(kbps, 0, period) <= video);
        let shards = |kbps: u32| {
            let payload = (f64::from(kbps) * 125. * period_secs).ceil() as usize;
            (payload + header).div_ceil(slice)
        };
        let packetizer = self.packetizer(fec);
        let wire_packet = self.packet_size
            + 16
            + if self.encrypted { 32 } else { 0 }
            + crate::network_pacing::overhead(true);
        let secs = period_secs.max(1e-6);
        let max_packets = highest(4 * 255, &|p| {
            (p as f64 * wire_packet as f64 * 8. / secs).ceil() as u64 <= video
        }) as usize;
        while upper > 0 {
            let data = shards(upper);
            if data > 4 * 255 || fits(upper) {
                return upper;
            }
            let limit = if header < slice {
                highest_gf8_data_shards(data - 1, fec, self.min_fec, max_packets)
            } else {
                (1..data).rev().find(|&n| {
                    crate::network_pacing::video_frame_wire_rate_bps_for_header(
                        &packetizer,
                        (n * slice).saturating_sub(header).max(1),
                        period,
                        true,
                        false,
                        0,
                        header,
                    ) <= video
                })
            };
            let Some(limit) = limit else {
                break;
            };
            upper = highest(upper - 1, &|kbps| shards(kbps) <= limit);
        }
        1
    }

    pub(crate) fn total_bps(&self, kbps: u32, fec: usize, period: Duration) -> u64 {
        // Round up so converting this wire allowance back to an encoder
        // bitrate cannot lose the last Kbps of a minimum viable frame.
        (self.video_bps(kbps, fec, period) * 10).div_ceil(9) + self.audio_bps
    }

    pub(crate) fn minimum_encoder_kbps(
        &self,
        ceiling: u32,
        fec: usize,
        period: Duration,
    ) -> Option<u32> {
        if ceiling == 0 {
            return None;
        }
        let Some(records) = self.pyrowave_records else {
            return Some(1);
        };
        // PyroWave skips encoding below 16 image bytes. Records must first
        // pay for whole wire packets and their minimum critical parity;
        // legacy framing also reserves parity inside its picture allowance.
        let scheme = if self.fec_gf16 {
            crate::fec_gf16::FecScheme::Gf16
        } else {
            crate::fec_gf16::FecScheme::Gf8
        };
        let fits = |kbps| {
            crate::pyrowave::budget_with_header_and_scheme(
                kbps,
                period,
                self.packet_size,
                records,
                fec.min(255) as u32,
                self.min_fec,
                self.header_bytes,
                scheme,
            ) >= 16
        };
        if !fits(ceiling) {
            return None;
        }
        if fits(1) {
            return Some(1);
        }
        let (mut lo, mut hi) = (1, ceiling);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if fits(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Some(lo)
    }
}

/// Encoder bitrate floor and ceiling (kbps) shared by link-rate and congestion control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitrateBounds {
    pub ceiling_kbps: u32,
    pub floor_kbps: u32,
    /// True for PyroWave streams whose ceiling is already at or below PyroWave's detail floor.
    pub pyrowave_no_room: bool,
}

impl BitrateBounds {
    /// Encoder kbps floor for conventional codecs (H.264, HEVC, AV1).
    pub const FLOOR_KBPS: u32 = 2_000;

    /// Compute ceiling and floor encoder kbps for `stream` under optional `max_kbps` (`0`: none).
    pub fn for_stream(stream: &Negotiated, max_kbps: u32, cap_at_rtsp_max: bool) -> Self {
        let mut ceiling = stream.bitrate_kbps;
        if cap_at_rtsp_max {
            ceiling = ceiling.min(crate::rtsp::max_bitrate_kbps_for(stream.codec));
        }
        if max_kbps > 0 {
            ceiling = ceiling.min(max_kbps);
        }
        let pyrowave = stream.codec == 3;
        let lowest = if pyrowave {
            crate::link_rate::pyrowave_floor_kbps(stream)
        } else {
            Self::FLOOR_KBPS
        };
        let pyrowave_no_room = pyrowave && lowest >= ceiling;
        let floor_kbps = if pyrowave_no_room {
            (ceiling / 2).max(1).min(ceiling)
        } else {
            lowest.min(ceiling)
        };
        Self {
            ceiling_kbps: ceiling,
            floor_kbps,
            pyrowave_no_room,
        }
    }
}

/// Total GF(2^8) wire packets for `n` data shards under a fixed `(blocks, pct)` layout.
fn gf8_layout_packets(n: usize, blocks: usize, pct: usize, min_fec: usize) -> usize {
    let aligned = n.div_ceil(blocks);
    let mut sum = 0;
    for block in 0..blocks {
        let d = n.saturating_sub(block * aligned).min(aligned);
        if d > 0 {
            sum += d + crate::pyrowave::fec_parameters(d, pct, min_fec).0;
        }
    }
    sum
}

/// Exact highest data-shard count in `1..=max_data` whose GF(2^8) wire packet
/// count does not exceed `max_packets`. Partitions `1..=max_data` from high to
/// low into constant-`(blocks, pct)` segments and binary-searches each residue
/// class `m = blocks * pb - r` (strictly increasing in `pb` once every block
/// is above `min_fec`'s threshold).
fn highest_gf8_data_shards(
    max_data: usize,
    fec: usize,
    min_fec: usize,
    max_packets: usize,
) -> Option<usize> {
    if max_data == 0 || max_packets == 0 {
        return None;
    }
    let mut hi = max_data.min(max_packets);
    while hi > 0 {
        let (blocks, pct) = crate::packet::conventional_fec(hi, fec, min_fec);
        // Binary search the lowest shard count sharing this exact `(blocks, pct)`.
        let seg_lo = if crate::packet::conventional_fec(1, fec, min_fec) == (blocks, pct) {
            1
        } else {
            let mut lo = 1usize;
            let mut rhi = hi;
            while lo < rhi {
                let mid = lo + (rhi - lo) / 2;
                if crate::packet::conventional_fec(mid, fec, min_fec) == (blocks, pct) {
                    rhi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            lo
        };
        if pct == 0 {
            // Zero parity: total packets == data shards, so the top of this
            // segment is immediately the highest affordable shard count.
            return Some(hi);
        }
        if seg_lo <= max_packets {
            let min_ok_data = if min_fec == 0 {
                1
            } else {
                (100 * min_fec.saturating_sub(1)) / pct + 1
            };
            let mut best = 0usize;
            for r in 0..blocks {
                let pb_lo = (seg_lo + r).div_ceil(blocks).max(1);
                let pb_hi = (hi + r) / blocks;
                if pb_lo > pb_hi {
                    continue;
                }
                let mono_lo = pb_lo.max(min_ok_data.saturating_add(r));
                if mono_lo <= pb_hi {
                    // For `pb >= min_ok_data + r`, every block is >= min_ok_data so
                    // `gf8_layout_packets(blocks * pb - r, ...)` is strictly increasing.
                    let first = blocks * mono_lo - r;
                    if gf8_layout_packets(first, blocks, pct, min_fec) <= max_packets {
                        let mut b_lo = mono_lo;
                        let mut b_hi = pb_hi;
                        while b_lo < b_hi {
                            let mid = b_lo + (b_hi - b_lo).div_ceil(2);
                            if gf8_layout_packets(blocks * mid - r, blocks, pct, min_fec)
                                <= max_packets
                            {
                                b_lo = mid;
                            } else {
                                b_hi = mid - 1;
                            }
                        }
                        best = best.max(blocks * b_lo - r);
                    }
                }
                // Check the small prefix where `minimum_parity` can round down
                // as `data` increases.
                let prefix_hi = pb_hi.min(mono_lo.saturating_sub(1));
                for pb in (pb_lo..=prefix_hi).rev() {
                    let m = blocks * pb - r;
                    if m <= best {
                        break;
                    }
                    if gf8_layout_packets(m, blocks, pct, min_fec) <= max_packets {
                        best = m;
                        break;
                    }
                }
            }
            if best > 0 {
                return Some(best);
            }
        }
        hi = seg_lo - 1;
    }
    None
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod gf8_search_tests {
    use super::*;

    #[test]
    fn highest_gf8_data_shards_matches_linear_scan_exhaustively() {
        for fec in [1, 5, 10, 15, 20, 25, 33, 50, 75, 90, 99, 100] {
            for min_fec in [0, 1, 2, 4, 10, 20] {
                let mut packets = [0usize; 4 * 255 + 1];
                for (n, slot) in packets.iter_mut().enumerate().skip(1) {
                    let (blocks, pct) = crate::packet::conventional_fec(n, fec, min_fec);
                    *slot = gf8_layout_packets(n, blocks, pct, min_fec);
                }
                for max_data in [1, 17, 64, 255, 512, 1020] {
                    for budget in [0, 1, 5, 12, 30, 71, 72, 200, 255, 500, 796, 1020] {
                        let expected = (1..=max_data).rev().find(|&n| packets[n] <= budget);
                        let actual = highest_gf8_data_shards(max_data, fec, min_fec, budget);
                        assert_eq!(
                            actual, expected,
                            "fec={fec} min_fec={min_fec} max_data={max_data} budget={budget}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn encoder_kbps_closed_form_matches_reference_binary_search() {
        let ref_encoder_kbps =
            |b: WireBudget, total_bps: u64, ceiling: u32, fec: usize, period: Duration| -> u32 {
                let video = total_bps.saturating_sub(b.audio_bps) * 9 / 10;
                let top = ceiling.max(1);
                let highest = |mut hi: u32, accept: &dyn Fn(u32) -> bool| {
                    let mut lo = 0;
                    while lo < hi {
                        let mid = lo + (hi - lo).div_ceil(2);
                        if accept(mid) {
                            lo = mid;
                        } else {
                            hi = mid - 1;
                        }
                    }
                    lo
                };
                let fits = |kbps: u32| b.video_bps(kbps, fec, period) <= video;
                if fits(top) {
                    return top;
                }
                if fec == 0 {
                    return highest(top, &fits).max(1);
                }
                let mut upper = highest(top, &|kbps| b.video_bps(kbps, 0, period) <= video);
                let slice = b.packet_size.saturating_sub(16).max(1);
                let header = b.header_bytes;
                let period_secs = period.as_secs_f64();
                let shards = |kbps: u32| {
                    let payload = (f64::from(kbps) * 125. * period_secs).ceil() as usize;
                    (payload + header).div_ceil(slice)
                };
                let packetizer = b.packetizer(fec);
                while upper > 0 {
                    let data = shards(upper);
                    if data > 4 * 255 || fits(upper) {
                        return upper;
                    }
                    let limit = (1..data).rev().find(|&n| {
                        crate::network_pacing::video_frame_wire_rate_bps_for_header(
                            &packetizer,
                            (n * slice).saturating_sub(header).max(1),
                            period,
                            true,
                            false,
                            0,
                            header,
                        ) <= video
                    });
                    let Some(limit) = limit else {
                        break;
                    };
                    upper = highest(upper - 1, &|kbps| shards(kbps) <= limit);
                }
                1
            };

        for encrypted in [false, true] {
            for packet_size in [1024, 1392] {
                for min_fec in [0, 2, 4] {
                    let b = WireBudget {
                        packet_size,
                        min_fec,
                        encrypted,
                        fec_gf16: false,
                        header_bytes: 16,
                        audio_bps: 512_000,
                        pyrowave_records: None,
                    };
                    for period in [
                        Duration::from_nanos(16_666_667),
                        Duration::from_nanos(8_333_333),
                        Duration::from_nanos(4_166_667),
                    ] {
                        for fec in [0, 5, 20, 40, 80] {
                            for ceiling in [10_000, 60_000, 150_000] {
                                for total_bps in [
                                    0,
                                    500_000,
                                    1_000_000,
                                    2_500_000,
                                    8_000_000,
                                    18_500_000,
                                    35_000_000,
                                    75_000_000,
                                    200_000_000,
                                ] {
                                    assert_eq!(
                                        b.encoder_kbps(total_bps, ceiling, fec, period),
                                        ref_encoder_kbps(b, total_bps, ceiling, fec, period),
                                        "enc={encrypted} pkt={packet_size} min={min_fec} fec={fec} ceil={ceiling} bps={total_bps} p={period:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
