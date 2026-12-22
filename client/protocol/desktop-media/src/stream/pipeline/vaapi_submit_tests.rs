//! Linux VA-API integration through the stream's real frame receiver, decoder and presentation queue.

use super::*;
use crate::native_decode::Codec;
use nightjar_core::sdp::{COLORSPACE_REC_709, VIDEO_FORMAT_H264, VIDEO_FORMAT_H265};
use nightjar_core::video::{FrameType, VideoConfig, VideoEvent, VideoReceiver};

const GOP: usize = 24;
const FRAMES: usize = GOP * 2;

/// Feed the first IDR and following inter frames as single-block host packets without parity.
/// This builds genuine padded Frames, with the same parameter-set handling as a live stream.
fn clip_frames(format: u32, bytes: &[u8]) -> Vec<Frame> {
    // The bundled HEVC prefix SEI spans packets, so the IDR arrives in a later packet.
    const PAYLOAD: usize = 1024 - 16;
    let clip = crate::mp4::read(bytes).expect("bundled clip");
    assert_eq!(clip.samples.len(), GOP);
    let mut receiver = VideoReceiver::new(VideoConfig {
        format,
        packet_size: PAYLOAD + 16,
        app_version: [7, 1, 431, -1],
        rfi: false,
        pyrowave_records: false,
        colorspace: nightjar_core::video::COLORSPACE_REC_709,
        encryption_key: None,
        early_chunks: false,
        capture_timing: false,
    });
    let mut sequence = 0u32;
    let mut events = Vec::new();
    for (index, sample) in clip.samples.iter().cycle().take(FRAMES).enumerate() {
        let number = index as u32 + 1;
        let mut data = vec![1, 0, 0, if index % GOP == 0 { 2 } else { 1 }];
        let last = (sample.len() + 7) % PAYLOAD + 1;
        data.extend_from_slice(&(last as u16).to_le_bytes());
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(sample);
        let count = data.len().div_ceil(PAYLOAD);
        for (i, chunk) in data.chunks(PAYLOAD).enumerate() {
            let mut packet = [0u8; PAYLOAD + 32];
            packet[0] = 0x90;
            packet[2..4].copy_from_slice(&(sequence as u16).to_be_bytes());
            packet[4..8].copy_from_slice(&(number * 1500).to_be_bytes());
            packet[16..20].copy_from_slice(&(sequence << 8).to_le_bytes());
            packet[20..24].copy_from_slice(&number.to_le_bytes());
            packet[24] = 1 | if i == 0 { 4 } else { 0 } | if i + 1 == count { 2 } else { 0 };
            packet[26] = 0x10;
            let fec = ((i as u32) << 12) | ((count as u32) << 22);
            packet[28..32].copy_from_slice(&fec.to_le_bytes());
            packet[32..32 + chunk.len()].copy_from_slice(chunk);
            receiver.receive(&packet, 1_000_000 + u64::from(number) * 16_667, &mut events);
            sequence += 1;
        }
    }
    let frames: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event {
            VideoEvent::Frame(frame) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), FRAMES);
    for gop in frames.as_chunks::<GOP>().0 {
        assert_eq!(gop[0].frame_type, FrameType::Idr);
        assert!(
            gop[1..]
                .iter()
                .all(|frame| frame.frame_type == FrameType::P)
        );
    }
    frames
}

#[test]
fn vaapi_submit_clips_include_an_idr_and_inter_frames() {
    clip_frames(VIDEO_FORMAT_H264, crate::latency_bench::H264_CLIP);
    clip_frames(VIDEO_FORMAT_H265, crate::latency_bench::HEVC_CLIP);
}

fn check_exports(codec: Codec, format: u32, bytes: &[u8]) {
    if !vaapi_direct::probe_found(codec) {
        eprintln!("skipped: no VA-API render node offers {codec:?} decoding");
        return;
    }
    let frames = clip_frames(format, bytes);
    let shared = Shared::new(Arc::new(|| {}), 8);
    let mut decoder = Decoder::new(shared.clone(), Hardware::None);
    let setup = VideoSetup {
        format,
        width: 1920,
        height: 1080,
        logical_width: 1920,
        logical_height: 1080,
        fps: 60,
        chroma_packing: 0,
        color_space: COLORSPACE_REC_709,
        color_range: 0,
    };
    // Install only this backend, independent of other devices and any process-wide overrides.
    decoder.setup = Some(setup);
    decoder.vaapi_direct = Some(vaapi_direct::VaapiDirect::new(setup, shared.clone()));
    let mut held: Option<crate::native_decode::VaapiOutputLease> = None;
    for (index, frame) in frames.iter().enumerate() {
        let number = index as u32 + 1;
        assert_eq!(
            decoder.submit(frame),
            DecodeStatus::Ok,
            "{codec:?} frame {number}"
        );
        let decoded = lock(&shared.frames)
            .pop_front()
            .expect("one picture per submission");
        assert_eq!((decoded.number, decoded.rtp), (number, number * 1500));
        let media::Picture::VaapiVideo { lease, meta } = decoded.picture else {
            panic!("expected a leased VA-API surface for frame {number}");
        };
        assert_eq!((meta.width, meta.height), (setup.width, setup.height));
        assert_eq!(meta.pts, (i64::from(number) << 32) | i64::from(decoded.rtp));
        let descriptor = lease.descriptor().expect("export the decoded picture");
        crate::dmabuf::check_nv12_layers(descriptor).expect("NV12 layers");
        assert_eq!(descriptor.width, meta.coded_width as u32);
        assert_eq!(descriptor.height, meta.coded_height as u32);
        if let Some(previous) = &held {
            assert_eq!(
                lease.generation(),
                previous.generation(),
                "unexpected session restart"
            );
            assert_ne!(
                lease.surface(),
                previous.surface(),
                "overwrote a presenter lease"
            );
        }
        held = Some(lease.clone_ref());
        assert!(lock(&shared.frames).is_empty());
    }
    assert_eq!(shared.counters.decode_errors.load(Ordering::Relaxed), 0);
    assert_eq!(
        shared.counters.decoded.load(Ordering::Relaxed),
        FRAMES as u64
    );
    eprintln!("verified {FRAMES} {codec:?} VA-API pictures in order, including DMA-BUF exports");
    decoder.cleanup();
}

#[test]
#[ignore = "requires a VA-API device and libva (Linux host/NUC)"]
fn vaapi_submit_h264_exports_on_real_hardware() {
    check_exports(
        Codec::H264,
        VIDEO_FORMAT_H264,
        crate::latency_bench::H264_CLIP,
    );
}

#[test]
#[ignore = "requires a VA-API device and libva (Linux host/NUC)"]
fn vaapi_submit_hevc_exports_on_real_hardware() {
    check_exports(
        Codec::Hevc,
        VIDEO_FORMAT_H265,
        crate::latency_bench::HEVC_CLIP,
    );
}
