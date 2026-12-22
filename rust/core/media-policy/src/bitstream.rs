//! Minimal bounded SPS edit for H.264 long-term reference packet-loss recovery.
mod h264;
mod hevc;
pub(crate) mod rbsp;

pub use h264::FrameNumbers;
pub use hevc::{ORDER_WINDOW, POC_LSB_BITS, PictureOrder};
pub use rbsp::Unsupported;

use std::borrow::Cow;

/// The header rewrites AMF's H.264 and HEVC need before a client that
/// dropped frames until a long-term reference repair can decode it. AV1
/// names its references by slot with an explicit order hint: none.
pub enum RepairHeaders {
    H264(Box<FrameNumbers>),
    Hevc(Box<PictureOrder>),
}
impl RepairHeaders {
    pub fn for_codec(codec: u8) -> Option<Self> {
        match codec {
            0 => Some(Self::H264(Box::default())),
            1 => Some(Self::Hevc(Box::default())),
            _ => None,
        }
    }
    /// `skipped` counts the frames since the IDR the client never decoded.
    pub fn rewrite(&mut self, bytes: &[u8], skipped: u64) -> Result<Option<Vec<u8>>, Unsupported> {
        match self {
            Self::H264(numbers) => numbers.rewrite(bytes, skipped),
            Self::Hevc(order) => order.rewrite(bytes),
        }
    }
}

/// The bytes a stream sends: the encoder's own, untouched, unless it keeps
/// [`RepairHeaders`] because it negotiated long-term reference repair.
pub fn repaired<'a>(
    headers: Option<&mut RepairHeaders>,
    bytes: &'a [u8],
    skipped: u64,
) -> Result<Cow<'a, [u8]>, Unsupported> {
    Ok(match headers {
        Some(headers) => headers
            .rewrite(bytes, skipped)?
            .map_or(Cow::Borrowed(bytes), Cow::Owned),
        None => Cow::Borrowed(bytes),
    })
}

fn allow_gaps(sps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() > 4096 || sps.first()? & 31 != 7 {
        return None;
    }
    let (mut rbsp, _) = rbsp::unescape(&sps[1..], usize::MAX);
    let parsed = h264::parse_sps(&rbsp, false).ok()?;
    if !matches!(
        parsed.profile,
        66 | 77
            | 88
            | 100
            | 110
            | 122
            | 244
            | 44
            | 83
            | 86
            | 118
            | 128
            | 138
            | 139
            | 134
            | 135
            | 144
    ) {
        return None;
    }
    let gap = parsed.gaps_bit;
    rbsp[gap / 8] |= 1 << (7 - gap % 8);
    let mut output = vec![sps[0]];
    rbsp::escape(&rbsp, &mut output);
    Some(output)
}
/// Preserve every NAL except the SPS flag allowing missing frame numbers.
/// Hardware LTR references remain usable when a decoder inserts placeholders
/// for packets deliberately discarded during Moonlight's recovery window.
pub fn h264_reference_recovery(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    h264_reference_recovery_into(bytes, &mut output);
    output
}

/// [`h264_reference_recovery`] into `output`, which is cleared first and
/// keeps its capacity, so a pooled buffer takes a keyframe without a new
/// allocation.
pub fn h264_reference_recovery_into(bytes: &[u8], output: &mut Vec<u8>) {
    output.clear();
    output.reserve(bytes.len());
    let mut at = 0;
    while let Some(code) = start_code(bytes, at) {
        output.extend_from_slice(&bytes[at..code]);
        let prefix = if bytes[code..].starts_with(&[0, 0, 0, 1]) {
            4
        } else {
            3
        };
        let start = code + prefix;
        output.extend_from_slice(&bytes[code..start]);
        let end = start_code(bytes, start).unwrap_or(bytes.len());
        match allow_gaps(&bytes[start..end]) {
            Some(sps) => output.extend_from_slice(&sps),
            None => output.extend_from_slice(&bytes[start..end]),
        }
        at = end;
    }
    output.extend_from_slice(&bytes[at..]);
}

/// The first start code at or after `from`, where the byte scan would find
/// it: `00 00 01`, or the zero before it when that zero opens a four-byte
/// `00 00 00 01`.
fn start_code(bytes: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    while at + 3 <= bytes.len() {
        let third = bytes[at + 2];
        if third > 1 {
            // No start code begins at `at`, `at + 1` or `at + 2`.
            at += 3;
        } else if third == 1 && bytes[at] == 0 && bytes[at + 1] == 0 {
            return Some(if at > from && bytes[at - 1] == 0 {
                at - 1
            } else {
                at
            });
        } else {
            at += 1;
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_and_unrelated_nals_are_unchanged_and_edits_are_idempotent() {
        for length in 0..256 {
            let bytes = vec![0u8; length];
            assert_eq!(h264_reference_recovery(&bytes), bytes);
        }
        let nal = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0, 0, 3, 1];
        assert_eq!(h264_reference_recovery(&nal), nal);
        let sps = [0, 0, 0, 1, 0x67, 0x42, 0, 0x1f, 0xe5, 0x88, 0x68];
        let edited = h264_reference_recovery(&sps);
        assert_ne!(edited, sps);
        assert_eq!(h264_reference_recovery(&edited), edited);
        for end in 0..sps.len() {
            let bytes = &sps[..end];
            let edited = h264_reference_recovery(bytes);
            assert_eq!(h264_reference_recovery(&edited), edited);
        }
    }
    #[test]
    fn a_stream_without_repair_headers_sends_the_encoders_bytes() {
        let stream: &[u8] = include_bytes!("bitstream/fixtures/amf-hevc-ltr.bin");
        assert!(RepairHeaders::for_codec(2).is_none());
        for skipped in [0, 5] {
            let sent = repaired(None, stream, skipped).unwrap();
            assert!(matches!(sent, Cow::Borrowed(bytes) if std::ptr::eq(bytes, stream)));
        }
        let mut hevc = RepairHeaders::for_codec(1);
        assert!(matches!(
            repaired(hevc.as_mut(), stream, 0),
            Ok(Cow::Owned(_))
        ));
        let mut h264 = RepairHeaders::for_codec(0);
        let stream: &[u8] = include_bytes!("bitstream/fixtures/amf-h264-ltr.bin");
        let sent = repaired(h264.as_mut(), stream, 0).unwrap();
        assert!(matches!(sent, Cow::Borrowed(bytes) if std::ptr::eq(bytes, stream)));
    }
    /// The byte-by-byte recovery as it stood before the start-code scan: the
    /// reference the new functions must match exactly.
    fn reference_recovery(bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            let prefix = if bytes[at..].starts_with(&[0, 0, 0, 1]) {
                4
            } else if bytes[at..].starts_with(&[0, 0, 1]) {
                3
            } else {
                output.push(bytes[at]);
                at += 1;
                continue;
            };
            output.extend_from_slice(&bytes[at..at + prefix]);
            let start = at + prefix;
            let end = (start..bytes.len())
                .find(|&index| {
                    bytes[index..].starts_with(&[0, 0, 1])
                        || bytes[index..].starts_with(&[0, 0, 0, 1])
                })
                .unwrap_or(bytes.len());
            if let Some(sps) = allow_gaps(&bytes[start..end]) {
                output.extend(sps);
            } else {
                output.extend_from_slice(&bytes[start..end]);
            }
            at = end;
        }
        output
    }
    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    /// Both forms against the reference, the second into a buffer holding
    /// stale bytes.
    fn assert_matches_reference(bytes: &[u8]) {
        let expected = reference_recovery(bytes);
        assert_eq!(
            h264_reference_recovery(bytes),
            expected,
            "input {bytes:02x?}"
        );
        let mut output = vec![0xee; 7];
        h264_reference_recovery_into(bytes, &mut output);
        assert_eq!(output, expected, "input {bytes:02x?}");
    }
    const SPS: [u8; 11] = [0, 0, 0, 1, 0x67, 0x42, 0, 0x1f, 0xe5, 0x88, 0x68];
    #[test]
    fn start_code_scan_matches_the_reference_on_fixtures() {
        let h264: &[u8] = include_bytes!("bitstream/fixtures/amf-h264-ltr.bin");
        let hevc: &[u8] = include_bytes!("bitstream/fixtures/amf-hevc-ltr.bin");
        assert_matches_reference(h264);
        assert_matches_reference(hevc);
        // Cut mid-NAL and mid-start-code, at every length of the head.
        for end in 0..h264.len().min(1024) {
            assert_matches_reference(&h264[..end]);
        }
    }
    #[test]
    fn start_code_scan_matches_the_reference_on_synthetic_streams() {
        let slice: &[u8] = &[0x65, 0x88, 0x84, 0, 0, 3, 1];
        let streams: [Vec<u8>; 9] = [
            // Four- and three-byte start codes, SPS and slice.
            SPS.to_vec(),
            [&SPS[1..], slice].concat(),
            [&SPS[..], slice].concat(),
            [&SPS[..], &SPS[..]].concat(),
            // Leading garbage, zeros included, before either start code.
            [&[7, 0][..], &SPS[..]].concat(),
            [&[0, 0, 0, 0, 1][..], &SPS[4..]].concat(),
            [&[0, 0, 0][..], &SPS[1..]].concat(),
            // Trailing zeros, after a slice and after an SPS.
            [&SPS[..], &[0, 0, 0][..]].concat(),
            [slice, &[0, 0][..]].concat(),
        ];
        for stream in &streams {
            for end in 0..=stream.len() {
                assert_matches_reference(&stream[..end]);
            }
        }
        // An empty NAL between start codes.
        assert_matches_reference(&[0, 0, 0, 1, 0, 0, 0, 1, 0x67, 0x42, 0, 0x1f]);
    }
    #[test]
    fn start_code_scan_matches_the_reference_on_random_buffers() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..3000 {
            let mut bytes = Vec::new();
            // Some start from an SPS with a few bytes changed, so the SPS
            // rewrite runs as well as the scan.
            if xorshift(&mut state).is_multiple_of(3) {
                bytes.extend_from_slice(&SPS);
                for _ in 0..xorshift(&mut state) % 3 {
                    let at = xorshift(&mut state) as usize % bytes.len();
                    bytes[at] ^= xorshift(&mut state) as u8;
                }
            }
            let length = (xorshift(&mut state) % 120) as usize;
            for _ in 0..length {
                bytes.push(match xorshift(&mut state) % 8 {
                    0..=2 => 0,
                    3 => 1,
                    4 => 3,
                    5 => 0x67,
                    _ => xorshift(&mut state) as u8,
                });
            }
            assert_matches_reference(&bytes);
        }
    }
    /// Rewrites whole AMF streams frame by frame and prints the time each
    /// frame took, and what copying it alone takes. `BUTTERPOLLO_TEST_REWRITE`
    /// lists `<h264|hevc>,<in>,<out>` separated by `;`, each optionally with
    /// `,<from>,<skipped>`: H.264 frames from index `from` on as if the client
    /// skipped `skipped`. Run it in a release build.
    #[test]
    #[ignore = "reads and writes task-owned stream files"]
    fn rewrite_time_per_frame() {
        let specs = std::env::var("BUTTERPOLLO_TEST_REWRITE").expect("BUTTERPOLLO_TEST_REWRITE");
        for spec in specs.split(';') {
            let fields: Vec<&str> = spec.split(',').collect();
            let hevc = fields[0] == "hevc";
            let stream = std::fs::read(fields[1]).unwrap();
            let (from, skipped) = match fields.get(3..5) {
                Some([from, skipped]) => (from.parse().unwrap(), skipped.parse().unwrap()),
                _ => (usize::MAX, 0),
            };
            // A frame starts at the first unit after a slice that is not
            // followed by a later slice of the same picture.
            let mut cuts = vec![0];
            let mut after_slice = false;
            for (start, _) in rbsp::units(&stream) {
                let nal = &stream[start..];
                let (slice, first) = if hevc {
                    ((nal[0] >> 1) & 63 <= 21, nal[2] & 0x80 != 0)
                } else {
                    (matches!(nal[0] & 31, 1 | 5), nal[1] & 0x80 != 0)
                };
                if after_slice && (!slice || first) {
                    let mut cut = start - 3;
                    while cut > 0 && stream[cut - 1] == 0 {
                        cut -= 1;
                    }
                    cuts.push(cut);
                }
                after_slice = slice;
            }
            cuts.push(stream.len());
            let mut headers = RepairHeaders::for_codec(u8::from(hevc)).unwrap();
            let mut output = Vec::with_capacity(stream.len());
            let (mut times, mut copies) = (Vec::new(), Vec::new());
            for (index, cut) in cuts.windows(2).enumerate() {
                let frame = &stream[cut[0]..cut[1]];
                let skipped = if index >= from { skipped } else { 0 };
                let started = std::time::Instant::now();
                let copy = std::hint::black_box(frame.to_vec());
                copies.push(started.elapsed());
                drop(copy);
                let started = std::time::Instant::now();
                let sent = repaired(Some(&mut headers), frame, skipped)
                    .unwrap()
                    .into_owned();
                times.push(started.elapsed());
                output.extend_from_slice(&sent);
            }
            std::fs::write(fields[2], &output).unwrap();
            let percentile = |times: &mut Vec<std::time::Duration>, share: f64| {
                times.sort();
                times[((times.len() - 1) as f64 * share) as usize]
            };
            println!(
                "{}: {} frames, {} bytes: rewrite p50 {:?} p99 {:?} max {:?}; copy alone p50 {:?} p99 {:?}",
                fields[2],
                times.len(),
                stream.len(),
                percentile(&mut times, 0.5),
                percentile(&mut times, 0.99),
                percentile(&mut times, 1.0),
                percentile(&mut copies, 0.5),
                percentile(&mut copies, 0.99),
            );
        }
    }
}
