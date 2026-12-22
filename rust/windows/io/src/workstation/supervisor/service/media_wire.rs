//! Compact little-endian binary wire framing for the dedicated Workstation
//! `playback` and `microphone` pipes. Avoids JSON integer-array overhead while
//! preserving generation, monotonic sequence, exact sample-count bounds, and
//! zeroization of sensitive PCM buffers.

use super::PlaybackPacket;
use anyhow::{Result, bail, ensure};
use butterpollo_session::workstation::provider::audio::MAX_PLAYBACK_BLOCKS;
use zeroize::Zeroize;

pub(in crate::workstation) const MIC_SAMPLES: usize = 240;
pub(in crate::workstation) const PLAYBACK_SAMPLES: usize = 480;

pub(in crate::workstation) const MIC_REQ_HEADER_LEN: usize = 32;
pub(in crate::workstation) const MIC_RESP_LEN: usize = 24;
pub(in crate::workstation) const PLAYBACK_REQ_LEN: usize = 32;
pub(in crate::workstation) const PLAYBACK_RESP_HEADER_LEN: usize = 28;
pub(in crate::workstation) const PLAYBACK_BLOCK_HEADER_LEN: usize = 8;

const MIC_REQ_MAGIC: &[u8; 4] = b"RWMI";
const MIC_RESP_MAGIC: &[u8; 4] = b"RWMO";
const PLAYBACK_REQ_MAGIC: &[u8; 4] = b"RWPQ";
const PLAYBACK_RESP_MAGIC: &[u8; 4] = b"RWPR";
const VERSION: u8 = 1;

const MIC_KIND_SAMPLES: u8 = 1;
const MIC_KIND_CLEAR: u8 = 2;

const PLAYBACK_KIND_PULL: u8 = 1;
const PLAYBACK_KIND_STOP: u8 = 2;

const PLAYBACK_RESP_AUDIO: u8 = 1;
const PLAYBACK_RESP_DONE: u8 = 2;
const PLAYBACK_RESP_DENIED: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workstation) struct MicRequest {
    pub generation: u64,
    pub sequence: u64,
    pub age_us: u32,
    pub is_clear: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workstation) enum PlaybackReq {
    Pull { route: u64, limit: u8 },
    Stop { route: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workstation) enum PlaybackRespKind {
    Audio {
        count: u8,
    },
    Done,
    // Reserved for explicit server-side authorization denial replies.
    #[allow(dead_code)]
    Denied,
}

pub(in crate::workstation) enum PlaybackResp {
    Audio(Vec<PlaybackPacket>),
    Done,
    Denied,
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let slice: [u8; 2] = bytes
        .get(offset..offset + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("truncated binary media header"))?;
    Ok(u16::from_le_bytes(slice))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice: [u8; 4] = bytes
        .get(offset..offset + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("truncated binary media header"))?;
    Ok(u32::from_le_bytes(slice))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    let slice: [u8; 8] = bytes
        .get(offset..offset + 8)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("truncated binary media header"))?;
    Ok(u64::from_le_bytes(slice))
}

pub(in crate::workstation) fn encode_mic_request(
    out: &mut Vec<u8>,
    generation: u64,
    sequence: u64,
    age_us: u32,
    samples: &[i16],
) -> Result<()> {
    ensure!(generation != 0 && sequence != 0, "invalid mic frame id");
    let kind = if samples.is_empty() {
        MIC_KIND_CLEAR
    } else {
        ensure!(samples.len() == MIC_SAMPLES, "invalid mic sample count");
        MIC_KIND_SAMPLES
    };
    out.zeroize();
    out.clear();
    out.reserve(MIC_REQ_HEADER_LEN + samples.len() * 2);
    out.extend_from_slice(MIC_REQ_MAGIC);
    out.push(VERSION);
    out.push(kind);
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&generation.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&age_us.to_le_bytes());
    out.extend_from_slice(&(samples.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(())
}

pub(in crate::workstation) fn update_mic_request_age(frame: &mut [u8], age_us: u32) -> Result<()> {
    ensure!(
        frame.len() >= MIC_REQ_HEADER_LEN && &frame[0..4] == MIC_REQ_MAGIC,
        "invalid mic request buffer"
    );
    frame[24..28].copy_from_slice(&age_us.to_le_bytes());
    Ok(())
}

pub(in crate::workstation) fn decode_mic_request(
    bytes: &[u8],
    samples_out: &mut [i16; MIC_SAMPLES],
) -> Result<MicRequest> {
    ensure!(
        bytes.len() >= MIC_REQ_HEADER_LEN
            && &bytes[0..4] == MIC_REQ_MAGIC
            && bytes[4] == VERSION
            && bytes[6..8] == [0, 0]
            && bytes[30..32] == [0, 0],
        "malformed microphone frame"
    );
    let kind = bytes[5];
    let generation = read_u64(bytes, 8)?;
    let sequence = read_u64(bytes, 16)?;
    let age_us = read_u32(bytes, 24)?;
    let sample_count = usize::from(read_u16(bytes, 28)?);
    ensure!(generation != 0 && sequence != 0, "invalid mic frame id");
    let is_clear = match kind {
        MIC_KIND_CLEAR => {
            ensure!(
                sample_count == 0 && bytes.len() == MIC_REQ_HEADER_LEN,
                "malformed microphone clear frame"
            );
            true
        }
        MIC_KIND_SAMPLES => {
            ensure!(
                sample_count == MIC_SAMPLES && bytes.len() == MIC_REQ_HEADER_LEN + MIC_SAMPLES * 2,
                "malformed microphone sample frame"
            );
            let payload = &bytes[MIC_REQ_HEADER_LEN..];
            for (slot, pair) in samples_out.iter_mut().zip(payload.as_chunks::<2>().0) {
                *slot = i16::from_le_bytes(*pair);
            }
            false
        }
        _ => bail!("unknown microphone frame kind"),
    };
    Ok(MicRequest {
        generation,
        sequence,
        age_us,
        is_clear,
    })
}

pub(in crate::workstation) fn encode_mic_reply(
    generation: u64,
    sequence: u64,
    delivered: bool,
) -> Result<[u8; MIC_RESP_LEN]> {
    ensure!(generation != 0 && sequence != 0, "invalid mic reply id");
    let mut out = [0u8; MIC_RESP_LEN];
    out[0..4].copy_from_slice(MIC_RESP_MAGIC);
    out[4] = VERSION;
    out[5] = u8::from(delivered);
    out[8..16].copy_from_slice(&generation.to_le_bytes());
    out[16..24].copy_from_slice(&sequence.to_le_bytes());
    Ok(out)
}

pub(in crate::workstation) fn decode_mic_reply(bytes: &[u8]) -> Result<(u64, u64, bool)> {
    ensure!(
        bytes.len() == MIC_RESP_LEN
            && &bytes[0..4] == MIC_RESP_MAGIC
            && bytes[4] == VERSION
            && bytes[6..8] == [0, 0],
        "malformed microphone reply"
    );
    let delivered = match bytes[5] {
        0 => false,
        1 => true,
        _ => bail!("invalid microphone reply status"),
    };
    let generation = read_u64(bytes, 8)?;
    let sequence = read_u64(bytes, 16)?;
    ensure!(generation != 0 && sequence != 0, "invalid mic reply id");
    Ok((generation, sequence, delivered))
}

pub(in crate::workstation) fn encode_playback_request(
    generation: u64,
    sequence: u64,
    req: PlaybackReq,
) -> Result<[u8; PLAYBACK_REQ_LEN]> {
    ensure!(
        generation != 0 && sequence != 0,
        "invalid playback request id"
    );
    let (kind, arg, route) = match req {
        PlaybackReq::Pull { route, limit } => {
            ensure!(
                route != 0 && (1..=MAX_PLAYBACK_BLOCKS as u8).contains(&limit),
                "invalid playback pull request"
            );
            (PLAYBACK_KIND_PULL, limit, route)
        }
        PlaybackReq::Stop { route } => (PLAYBACK_KIND_STOP, 0, route),
    };
    let mut out = [0u8; PLAYBACK_REQ_LEN];
    out[0..4].copy_from_slice(PLAYBACK_REQ_MAGIC);
    out[4] = VERSION;
    out[5] = kind;
    out[6] = arg;
    out[8..16].copy_from_slice(&generation.to_le_bytes());
    out[16..24].copy_from_slice(&sequence.to_le_bytes());
    out[24..32].copy_from_slice(&route.to_le_bytes());
    Ok(out)
}

pub(in crate::workstation) fn decode_playback_request(
    bytes: &[u8],
) -> Result<(u64, u64, PlaybackReq)> {
    ensure!(
        bytes.len() == PLAYBACK_REQ_LEN
            && &bytes[0..4] == PLAYBACK_REQ_MAGIC
            && bytes[4] == VERSION
            && bytes[7] == 0,
        "malformed playback request"
    );
    let kind = bytes[5];
    let arg = bytes[6];
    let generation = read_u64(bytes, 8)?;
    let sequence = read_u64(bytes, 16)?;
    let route = read_u64(bytes, 24)?;
    ensure!(
        generation != 0 && sequence != 0,
        "invalid playback request id"
    );
    let req = match kind {
        PLAYBACK_KIND_PULL => {
            ensure!(
                route != 0 && (1..=MAX_PLAYBACK_BLOCKS as u8).contains(&arg),
                "invalid playback pull request"
            );
            PlaybackReq::Pull { route, limit: arg }
        }
        PLAYBACK_KIND_STOP => {
            ensure!(arg == 0, "invalid playback stop request");
            PlaybackReq::Stop { route }
        }
        _ => bail!("unknown playback request kind"),
    };
    Ok((generation, sequence, req))
}

pub(in crate::workstation) fn write_playback_resp_header(
    out: &mut Vec<u8>,
    generation: u64,
    sequence: u64,
    kind: PlaybackRespKind,
) -> Result<()> {
    ensure!(
        generation != 0 && sequence != 0,
        "invalid playback response id"
    );
    let (tag, count) = match kind {
        PlaybackRespKind::Audio { count } => {
            ensure!(
                usize::from(count) <= MAX_PLAYBACK_BLOCKS,
                "playback block count out of range"
            );
            (PLAYBACK_RESP_AUDIO, count)
        }
        PlaybackRespKind::Done => (PLAYBACK_RESP_DONE, 0),
        PlaybackRespKind::Denied => (PLAYBACK_RESP_DENIED, 0),
    };
    out.zeroize();
    out.clear();
    let expected = PLAYBACK_RESP_HEADER_LEN
        + usize::from(count) * (PLAYBACK_BLOCK_HEADER_LEN + PLAYBACK_SAMPLES * 2);
    out.reserve(expected);
    out.extend_from_slice(PLAYBACK_RESP_MAGIC);
    out.push(VERSION);
    out.push(tag);
    out.push(count);
    out.push(0);
    out.extend_from_slice(&generation.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]);
    Ok(())
}

pub(in crate::workstation) fn append_playback_block_f32(
    out: &mut Vec<u8>,
    age_us: u32,
    samples: &[f32],
) -> Result<()> {
    ensure!(
        samples.len() == PLAYBACK_SAMPLES,
        "invalid playback block sample count"
    );
    out.extend_from_slice(&age_us.to_le_bytes());
    out.extend_from_slice(&(PLAYBACK_SAMPLES as u16).to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    for &sample in samples {
        let quantized = (sample.clamp(-1., 1.) * 32767.) as i16;
        out.extend_from_slice(&quantized.to_le_bytes());
    }
    Ok(())
}

pub(in crate::workstation) fn decode_playback_response(
    bytes: &[u8],
) -> Result<(u64, u64, PlaybackResp)> {
    ensure!(
        bytes.len() >= PLAYBACK_RESP_HEADER_LEN
            && &bytes[0..4] == PLAYBACK_RESP_MAGIC
            && bytes[4] == VERSION
            && bytes[7] == 0
            && bytes[24..28] == [0u8; 4],
        "malformed playback response"
    );
    let tag = bytes[5];
    let count = usize::from(bytes[6]);
    let generation = read_u64(bytes, 8)?;
    let sequence = read_u64(bytes, 16)?;
    ensure!(
        generation != 0 && sequence != 0,
        "invalid playback response id"
    );
    let resp = match tag {
        PLAYBACK_RESP_AUDIO => {
            ensure!(
                count <= MAX_PLAYBACK_BLOCKS,
                "playback block count out of range"
            );
            let block_bytes = PLAYBACK_BLOCK_HEADER_LEN + PLAYBACK_SAMPLES * 2;
            let expected = PLAYBACK_RESP_HEADER_LEN
                .checked_add(
                    count
                        .checked_mul(block_bytes)
                        .ok_or_else(|| anyhow::anyhow!("playback response size overflow"))?,
                )
                .ok_or_else(|| anyhow::anyhow!("playback response size overflow"))?;
            ensure!(bytes.len() == expected, "malformed playback audio payload");
            let mut packets = Vec::with_capacity(count);
            let mut cursor = PLAYBACK_RESP_HEADER_LEN;
            for _ in 0..count {
                let age_us = read_u32(bytes, cursor)?;
                let sample_count = usize::from(read_u16(bytes, cursor + 4)?);
                let reserved = read_u16(bytes, cursor + 6)?;
                ensure!(
                    sample_count == PLAYBACK_SAMPLES && reserved == 0,
                    "malformed playback block header"
                );
                let payload = &bytes[cursor + PLAYBACK_BLOCK_HEADER_LEN..cursor + block_bytes];
                let mut samples = Vec::with_capacity(PLAYBACK_SAMPLES);
                for pair in payload.as_chunks::<2>().0 {
                    samples.push(i16::from_le_bytes(*pair));
                }
                packets.push(PlaybackPacket { age_us, samples });
                cursor += block_bytes;
            }
            PlaybackResp::Audio(packets)
        }
        PLAYBACK_RESP_DONE => {
            ensure!(
                count == 0 && bytes.len() == PLAYBACK_RESP_HEADER_LEN,
                "malformed playback done response"
            );
            PlaybackResp::Done
        }
        PLAYBACK_RESP_DENIED => {
            ensure!(
                count == 0 && bytes.len() == PLAYBACK_RESP_HEADER_LEN,
                "malformed playback denied response"
            );
            PlaybackResp::Denied
        }
        _ => bail!("unknown playback response kind"),
    };
    Ok((generation, sequence, resp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_binary_frame_round_trips_and_rejects_malformed_inputs() {
        let mut buf = Vec::new();
        let input: Vec<i16> = (0..MIC_SAMPLES).map(|i| (i as i16) - 120).collect();
        encode_mic_request(&mut buf, 7, 11, 420, &input).unwrap();
        assert_eq!(buf.len(), MIC_REQ_HEADER_LEN + MIC_SAMPLES * 2);
        update_mic_request_age(&mut buf, 999).unwrap();

        let mut decoded = [0i16; MIC_SAMPLES];
        let req = decode_mic_request(&buf, &mut decoded).unwrap();
        assert_eq!(
            req,
            MicRequest {
                generation: 7,
                sequence: 11,
                age_us: 999,
                is_clear: false,
            }
        );
        assert_eq!(&decoded[..], input.as_slice());

        // Clear frame round-trips cleanly.
        encode_mic_request(&mut buf, 7, 12, 0, &[]).unwrap();
        assert_eq!(buf.len(), MIC_REQ_HEADER_LEN);
        let clear = decode_mic_request(&buf, &mut decoded).unwrap();
        assert!(clear.is_clear);
        assert_eq!(clear.sequence, 12);

        // Wrong length, magic, version and reserved bytes fail closed.
        assert!(encode_mic_request(&mut buf, 7, 13, 0, &[1; 10]).is_err());
        let mut bad = buf.clone();
        bad[0] ^= 1;
        assert!(decode_mic_request(&bad, &mut decoded).is_err());
        let mut bad = buf.clone();
        bad[4] = 2;
        assert!(decode_mic_request(&bad, &mut decoded).is_err());
        let mut bad = buf.clone();
        bad[6] = 1;
        assert!(decode_mic_request(&bad, &mut decoded).is_err());

        let reply = encode_mic_reply(7, 11, true).unwrap();
        assert_eq!(decode_mic_reply(&reply).unwrap(), (7, 11, true));
        let mut bad_reply = reply;
        bad_reply[5] = 2;
        assert!(decode_mic_reply(&bad_reply).is_err());
    }

    #[test]
    fn playback_binary_frame_round_trips_and_rejects_malformed_inputs() {
        let req = encode_playback_request(3, 5, PlaybackReq::Pull { route: 9, limit: 6 }).unwrap();
        assert_eq!(
            decode_playback_request(&req).unwrap(),
            (3, 5, PlaybackReq::Pull { route: 9, limit: 6 })
        );
        assert!(
            encode_playback_request(
                3,
                5,
                PlaybackReq::Pull {
                    route: 9,
                    limit: (MAX_PLAYBACK_BLOCKS + 1) as u8,
                }
            )
            .is_err()
        );
        assert!(encode_playback_request(3, 5, PlaybackReq::Pull { route: 0, limit: 1 }).is_err());

        let mut buf = Vec::new();
        write_playback_resp_header(&mut buf, 3, 5, PlaybackRespKind::Audio { count: 2 }).unwrap();
        append_playback_block_f32(&mut buf, 10_000, &[0.5; PLAYBACK_SAMPLES]).unwrap();
        append_playback_block_f32(&mut buf, 5_000, &[-1.0; PLAYBACK_SAMPLES]).unwrap();

        let (generation, seq, resp) = decode_playback_response(&buf).unwrap();
        assert_eq!((generation, seq), (3, 5));
        let PlaybackResp::Audio(packets) = resp else {
            panic!("expected audio");
        };
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0].age_us, 10_000);
        assert_eq!(packets[0].samples, vec![16383; PLAYBACK_SAMPLES]);
        assert_eq!(packets[1].age_us, 5_000);
        assert_eq!(packets[1].samples, vec![-32767; PLAYBACK_SAMPLES]);

        // Truncated or trailing bytes fail closed.
        assert!(decode_playback_response(&buf[..buf.len() - 1]).is_err());
        let mut extra = buf.clone();
        extra.push(0);
        assert!(decode_playback_response(&extra).is_err());

        // Done and Denied reject non-zero count.
        write_playback_resp_header(&mut buf, 3, 6, PlaybackRespKind::Done).unwrap();
        let (_, _, resp) = decode_playback_response(&buf).unwrap();
        assert!(matches!(resp, PlaybackResp::Done));
        buf[6] = 1;
        assert!(decode_playback_response(&buf).is_err());
    }
}
