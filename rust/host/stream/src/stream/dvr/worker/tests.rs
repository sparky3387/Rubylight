//! Unit tests for the Stream DVR worker: state precedence, keyframe cadence, clips-folder
//! creation before quota checks, parameter-set fallback on bare keyframes, and reply delivery
//! when clip-writer spawn fails.

use super::*;
use butterpollo_session::session::Role;
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;

/// libx264, 200x120 High profile SPS and PPS for synthetic H.264 keyframes.
const H264_SPS: &[u8] = &[
    0x67, 0x64, 0x00, 0x0c, 0xac, 0xd9, 0x43, 0x44, 0x79, 0x65, 0xc0, 0x44, 0x00, 0x00, 0x03, 0x00,
    0x04, 0x00, 0x00, 0x03, 0x00, 0xf0, 0x3c, 0x50, 0xa6, 0x58,
];
const H264_PPS: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];

fn h264_idr(pts_us: u64, with_params: bool) -> VideoFrame {
    let mut data = Vec::new();
    let units: Vec<&[u8]> = if with_params {
        vec![H264_SPS, H264_PPS, &[0x65, 0x88, 0x84, 0x21, 0x01]]
    } else {
        vec![&[0x65, 0x88, 0x84, 0x21, 0x02]]
    };
    for unit in units {
        data.extend_from_slice(&[0, 0, 0, 1]);
        data.extend_from_slice(unit);
    }
    VideoFrame::new(pts_us, true, data)
}

fn h264_p(pts_us: u64, tag: u8) -> VideoFrame {
    let mut data = Vec::new();
    data.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9a, 0x22, tag]);
    VideoFrame::new(pts_us, false, data)
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rubylight-dvr-worker-{name}-{}-{:08x}",
            std::process::id(),
            rand::random::<u32>()
        ));
        Self(dir)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_running_recording_outranks_a_clip_being_saved_and_a_held_error() {
    let f = crate::state::test_support::Fixture::new();
    let shared = Shared::new(
        "dvr-state",
        "Game".into(),
        60,
        std::env::temp_dir(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.state(), (State::Armed, Reason::None));
    worker.error = Some((Reason::QuotaExceeded, Instant::now()));
    worker.pending_recording = Some(("20260101-100000-manual-0001".into(), Instant::now()));
    // The device keeps its Stop: the refused save was answered to its own request.
    assert_eq!(worker.state(), (State::Recording, Reason::None));
    worker.pending_recording = None;
    assert_eq!(worker.state(), (State::Error, Reason::QuotaExceeded));
}

#[test]
fn copies_lost_every_second_ask_no_more_keyframes_than_the_gop_cadence() {
    let f = crate::state::test_support::Fixture::new();
    let s = f.session(f.client(u32::MAX), Role::Stream);
    let shared = Shared::new(
        "dvr-drops",
        "Game".into(),
        60,
        std::env::temp_dir(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Arc::downgrade(&s), shared, limits);
    let start = Instant::now();
    worker.cadence.observe_idr(start);
    // A worker that falls behind every second waits for the cadence's next keyframe.
    for second in 1..cadence::GOP_SECS {
        let now = start + Duration::from_secs(second);
        worker.discontinuity(now);
        assert!(!s.dvr.take_keyframe(), "asked after {second} s");
    }
    // Once the last keyframe is a GOP old, one is asked for, and not again a second later.
    let due = start + Duration::from_secs(cadence::GOP_SECS);
    worker.discontinuity(due);
    assert!(s.dvr.take_keyframe());
    worker.discontinuity(due + Duration::from_millis(500));
    assert!(!s.dvr.take_keyframe());
    // A save the player asks for still asks at once.
    worker.cadence.observe_idr(due + Duration::from_secs(2));
    worker.ask_keyframe(due + Duration::from_secs(3));
    assert!(s.dvr.take_keyframe());
}

#[test]
fn save_clip_and_start_recording_create_clips_dir_before_make_room() {
    let f = crate::state::test_support::Fixture::new();
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };

    // save_clip: the writer thread's `writable` creates the folder before its `make_room`
    // refuses (quota_limit = 0), so the folder existing after the job is joined proves the
    // order — and that neither scan ran on this (mux) thread.
    let save_root = ScratchDir::new("save-dir");
    let save_dir = save_root.0.join("clips");
    assert!(!save_dir.exists());
    let shared = Shared::new("dvr-save-dir", "Game".into(), 60, save_dir.clone(), 0);
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    worker.video(h264_idr(0, true), false);
    let (tx, rx) = sync_channel(1);
    worker.save_clip(30, Reply::Api(tx));
    worker.poll_job(true);
    assert!(
        save_dir.is_dir(),
        "clips_dir must be created before make_room runs"
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(Answer::Refused(Reason::QuotaExceeded))
    ));

    // start_recording: creates an uncreated clips folder before make_room runs.
    let rec_root = ScratchDir::new("rec-dir");
    let rec_dir = rec_root.0.join("clips");
    assert!(!rec_dir.exists());
    let shared = Shared::new("dvr-rec-dir", "Game".into(), 60, rec_dir.clone(), 1 << 30);
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));
    assert!(rec_dir.is_dir());
    assert!(worker.pending_recording.is_some());

    // Refused network paths fail with IoError before touching the filesystem.
    let bad = Shared::new(
        "dvr-unc",
        "Game".into(),
        60,
        PathBuf::from(r"\\server\share\clips"),
        1 << 30,
    );
    let mut worker = Worker::new(f.host.clone(), Weak::new(), bad, limits);
    assert_eq!(worker.start_recording(), Err(Reason::IoError));
}

#[test]
fn pending_recording_waits_for_headers_then_reuses_rings_param_sets_on_bare_idr() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("bare-idr");
    let dir = root.0.join("clips");
    let shared = Shared::new("dvr-bare", "Game".into(), 60, dir, 1 << 30);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));

    // Before the ring has any parameter sets, a bare IDR keeps the recording pending instead of
    // failing with IoError.
    worker.video(h264_idr(0, false), false);
    assert!(worker.recording.is_none());
    assert!(worker.pending_recording.is_some());
    assert!(worker.error.is_none());

    // Once the ring has learned parameter sets from a full IDR, a later recording can open on a
    // bare IDR without repeated SPS/PPS.
    worker.pending_recording = None;
    worker.video(h264_idr(100_000, true), false);
    assert!(worker.ring.params_for(VideoCodec::H264).is_some());
    assert_eq!(worker.start_recording(), Ok(()));
    worker.video(h264_idr(200_000, false), false);
    assert!(worker.recording.is_some());
    assert!(worker.pending_recording.is_none());
    assert!(worker.error.is_none());
    worker.stop_recording(None);
}

#[test]
fn spawn_failure_answers_reply_with_io_error() {
    let f = crate::state::test_support::Fixture::new();
    let s = f.session(f.client(u32::MAX), Role::Stream);
    let shared = Shared::new(
        "dvr-spawn-fail",
        "Game".into(),
        60,
        std::env::temp_dir(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Arc::downgrade(&s), shared, limits);
    let err = std::io::Error::other("thread limit");

    let (tx, rx) = sync_channel(1);
    worker.spawn_failed(Reply::Api(tx), &err);
    assert!(matches!(rx.try_recv(), Ok(Answer::Failed(Reason::IoError))));
    assert_eq!(worker.state(), (State::Error, Reason::IoError));

    worker.spawn_failed(Reply::Control(42), &err);
    let frames = s.dvr.take_outgoing();
    assert_eq!(frames.len(), 1);
    let msg = Message::decode(&frames[0]).expect("clip result frame");
    assert!(matches!(
        msg,
        Message::Clip(ClipResult {
            request_id: 42,
            outcome: Outcome::Failed,
            reason: Reason::IoError,
            ..
        })
    ));
}

#[test]
fn buffered_recording_audio_counts_toward_live_quota_and_enforces_limit_when_video_stalls() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("audio-quota");
    let dir = root.0.join("clips");
    // Quota allows starting the recording (~1 KB init segment) and a small amount of audio,
    // then trips when buffered audio pushes projected usage past 4 KiB without a video flush.
    let quota_limit = 4096;
    let shared = Shared::new("dvr-audio-quota", "Game".into(), 60, dir, quota_limit);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared.clone(), limits);
    worker.info.audio = Some(OpusConfig::stereo());
    assert_eq!(worker.start_recording(), Ok(()));
    worker.video(h264_idr(0, true), false);
    assert!(worker.recording.is_some());

    // Push a small audio packet within quota and verify live quota includes buffered bytes.
    let written = worker.recording.as_ref().unwrap().written();
    worker.recording.as_mut().unwrap().audio(AudioPacket {
        pts_us: 10_000,
        samples: 240,
        data: Arc::new(vec![0x11; 512]),
    });
    worker.update_live();
    assert!(shared.live().quota_used_bytes >= written + 512);

    // Push enough audio while video stays static to exceed `quota_limit`.
    for i in 1..20u64 {
        worker.recording.as_mut().unwrap().audio(AudioPacket {
            pts_us: i * 20_000,
            samples: 240,
            data: Arc::new(vec![0x22; 512]),
        });
    }
    assert!(worker.tick(Instant::now()));
    assert!(worker.recording.is_none());
    assert_eq!(worker.state(), (State::Error, Reason::QuotaExceeded));
}

#[test]
fn in_band_drop_within_single_batch_blocks_post_drop_p_frames_in_ring_and_recording() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("in-band-drop");
    let dir = root.0.join("clips");
    let shared = Shared::new("dvr-in-band", "Game".into(), 60, dir.clone(), 1 << 30);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));

    let t0 = worker.origin + Duration::from_millis(1_000);
    let at = |ms: u64| t0 + Duration::from_millis(ms);

    // Single batch: IDR@0 (seq 0), P@33 (seq 1), [DROPPED P@66 (seq 2)], P@100 (seq 3),
    // P@133 (seq 4), IDR@166 (seq 5), P@200 (seq 6).
    let batch = vec![
        TapItem::Video {
            seq: 0,
            bytes: (*h264_idr(0, true).data).clone(),
            unit: TapUnit::Whole,
            idr: true,
            at: at(0),
            hdr: false,
        },
        TapItem::Video {
            seq: 1,
            bytes: (*h264_p(0, 1).data).clone(),
            unit: TapUnit::Whole,
            idr: false,
            at: at(33),
            hdr: false,
        },
        // seq 2 dropped due to channel overflow
        TapItem::Video {
            seq: 3,
            bytes: (*h264_p(0, 3).data).clone(),
            unit: TapUnit::Whole,
            idr: false,
            at: at(100),
            hdr: false,
        },
        TapItem::Video {
            seq: 4,
            bytes: (*h264_p(0, 4).data).clone(),
            unit: TapUnit::Whole,
            idr: false,
            at: at(133),
            hdr: false,
        },
        TapItem::Video {
            seq: 5,
            bytes: (*h264_idr(0, true).data).clone(),
            unit: TapUnit::Whole,
            idr: true,
            at: at(166),
            hdr: false,
        },
        TapItem::Video {
            seq: 6,
            bytes: (*h264_p(0, 6).data).clone(),
            unit: TapUnit::Whole,
            idr: false,
            at: at(200),
            hdr: false,
        },
    ];
    for item in batch {
        worker.take(item);
    }

    // Ring must contain ONLY [IDR@0, P@33, IDR@166, P@200] — never post-drop P@100 or P@133.
    let clip = worker.ring.snapshot(60_000_000).unwrap();
    let pts: Vec<u64> = clip.video.iter().map(|f| f.pts_us).collect();
    assert_eq!(pts, [1_000_000, 1_033_000, 1_166_000, 1_200_000]);
    assert!(clip.video[0].idr);
    assert!(!clip.video[1].idr);
    assert!(clip.video[2].idr);
    assert!(!clip.video[3].idr);

    // Finish the recording and verify the written MP4 holds exactly the same 4 valid frames
    // (no post-drop P@100 or P@133 leaked into the recorder).
    let (tx, rx) = sync_channel(1);
    worker.stop_recording(Some(Reply::Api(tx)));
    let summary = match rx.recv().unwrap() {
        Answer::Saved(summary) => summary,
        other => panic!("expected saved recording, got {other:?}"),
    };
    let mp4_path = crate::dvr_store::video_path(&dir, &summary.id);
    let mp4 = std::fs::read(&mp4_path).unwrap();
    let found = butterpollo_media_policy::dvr::salvage(&mut std::io::Cursor::new(&mp4)).unwrap();
    assert_eq!(found.valid_len, mp4.len() as u64);
    assert_eq!(found.fragments, 1);
    // Video ends at 200ms + last frame duration (~34ms) = ~234ms; verify 4 samples via box scan.
    let mut sample_count = 0usize;
    for pos in 0..mp4.len().saturating_sub(16) {
        if &mp4[pos + 4..pos + 8] == b"trun" {
            sample_count +=
                u32::from_be_bytes(mp4[pos + 12..pos + 16].try_into().unwrap()) as usize;
        }
    }
    assert_eq!(sample_count, 4, "post-drop P-frames must not enter MP4");
}

#[test]
fn in_band_drop_after_earlier_buffered_idr_keeps_pre_drop_gop_and_rejects_post_drop_p() {
    let f = crate::state::test_support::Fixture::new();
    let s = f.session(f.client(u32::MAX), Role::Stream);
    let receiver = s.dvr.arm().unwrap();
    let root = ScratchDir::new("earlier-idr-drop");
    let dir = root.0.join("clips");
    let shared = Shared::new("dvr-earlier-idr", "Game".into(), 60, dir, 1 << 30);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Arc::downgrade(&s), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));

    let t0 = worker.origin + Duration::from_millis(1_000);
    let at = |ms: u64| t0 + Duration::from_millis(ms);

    // Fill the tap channel so an earlier IDR@80 sits inside the channel before overflow:
    // seq 0: IDR@0, seq 1: P@10, seq 2: IDR@80, seq 3: P@90, seq 4..255: P-frames.
    s.dvr.video(
        (*h264_idr(0, true).data).clone(),
        TapUnit::Whole,
        true,
        at(0),
        false,
    );
    s.dvr.video(
        (*h264_p(0, 1).data).clone(),
        TapUnit::Whole,
        false,
        at(10),
        false,
    );
    s.dvr.video(
        (*h264_idr(0, true).data).clone(),
        TapUnit::Whole,
        true,
        at(80),
        false,
    );
    for i in 3..butterpollo_session::session::dvr_tap::CAPACITY {
        s.dvr.video(
            (*h264_p(0, i as u8).data).clone(),
            TapUnit::Whole,
            false,
            at(80 + (i as u64 - 2) * 10),
            false,
        );
    }
    // Channel is now full: next P-frame (seq 256) is dropped!
    s.dvr.video(
        (*h264_p(0, 0xee).data).clone(),
        TapUnit::Whole,
        false,
        at(3_000),
        false,
    );
    assert_eq!(s.dvr.video_drops(), 1);

    // Drain the channel and enqueue post-drop P@3010 (seq 257), post-drop IDR@3020 (seq 258),
    // and post-drop P@3030 (seq 259) — all processed before `check_drops(true, drops_before)`.
    let drops_before = s.dvr.video_drops();
    let mut items: Vec<TapItem> = receiver.try_iter().collect();
    s.dvr.video(
        (*h264_p(0, 0xf1).data).clone(),
        TapUnit::Whole,
        false,
        at(3_010),
        false,
    );
    s.dvr.video(
        (*h264_idr(0, true).data).clone(),
        TapUnit::Whole,
        true,
        at(3_020),
        false,
    );
    s.dvr.video(
        (*h264_p(0, 0xf2).data).clone(),
        TapUnit::Whole,
        false,
        at(3_030),
        false,
    );
    items.extend(receiver.try_iter());

    for item in items {
        worker.take(item);
    }
    // check_drops(true, drops_before) must NOT inject a spurious discontinuity after IDR@3020 + P@3030.
    worker.check_drops(true, drops_before);
    // Subsequent P@3040 (seq 260) must be accepted cleanly!
    s.dvr.video(
        (*h264_p(0, 0xf3).data).clone(),
        TapUnit::Whole,
        false,
        at(3_040),
        false,
    );
    for item in receiver.try_iter() {
        worker.take(item);
    }

    let clip = worker.ring.snapshot(60_000_000).unwrap();
    // Pre-drop frames: 256 frames (seq 0..=255). Post-drop: P@3010 dropped; IDR@3020, P@3030, P@3040 kept!
    assert_eq!(clip.video.len(), 256 + 3);
    let tail_pts: Vec<u64> = clip.video[255..].iter().map(|f| f.pts_us).collect();
    assert_eq!(
        tail_pts,
        [
            1_000_000 + (80 + 253 * 10) * 1_000,
            1_000_000 + 3_020_000,
            1_000_000 + 3_030_000,
            1_000_000 + 3_040_000,
        ]
    );
    assert!(clip.video[256].idr, "post-drop recovery starts on IDR@3020");
    worker.stop_recording(None);
}

#[test]
fn in_band_drop_mid_slice_discards_partial_frame_and_blocks_post_drop_p() {
    let f = crate::state::test_support::Fixture::new();
    let shared = Shared::new(
        "dvr-slice-drop",
        "Game".into(),
        60,
        std::env::temp_dir(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    let t0 = worker.origin + Duration::from_millis(1_000);
    let at = |ms: u64| t0 + Duration::from_millis(ms);

    worker.take(TapItem::Video {
        seq: 0,
        bytes: (*h264_idr(0, true).data).clone(),
        unit: TapUnit::Whole,
        idr: true,
        at: at(0),
        hdr: false,
    });
    // Start a sliced frame (seq 1), drop its Last slice (seq 2), then deliver a Whole P-frame (seq 3).
    worker.take(TapItem::Video {
        seq: 1,
        bytes: vec![0, 0, 0, 1, 0x41],
        unit: TapUnit::Slice(0),
        idr: false,
        at: at(33),
        hdr: false,
    });
    worker.take(TapItem::Video {
        seq: 3,
        bytes: (*h264_p(0, 3).data).clone(),
        unit: TapUnit::Whole,
        idr: false,
        at: at(66),
        hdr: false,
    });
    // Partial slice must be discarded and post-drop P-frame@66 must be rejected.
    let clip = worker.ring.snapshot(60_000_000).unwrap();
    assert_eq!(clip.video.len(), 1);
    assert_eq!(clip.video[0].pts_us, 1_000_000);

    // Next IDR (seq 4) recovers cleanly.
    worker.take(TapItem::Video {
        seq: 4,
        bytes: (*h264_idr(0, true).data).clone(),
        unit: TapUnit::Whole,
        idr: true,
        at: at(100),
        hdr: false,
    });
    let clip = worker.ring.snapshot(60_000_000).unwrap();
    assert_eq!(clip.video.len(), 2);
    assert_eq!(clip.video[1].pts_us, 1_100_000);
}

#[test]
fn background_recording_writer_writes_multiple_fragments_and_finalizes_cleanly() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("bg-rec-writer");
    let dir = root.0.join("clips");
    let shared = Shared::new("dvr-bg-rec", "Game".into(), 60, dir.clone(), 1 << 30);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));

    // Push 5 seconds of 30 fps video (2 full 2 s fragments + 1 s tail).
    for i in 0..150u64 {
        let pts_us = i * 33_333;
        let frame = if i % 30 == 0 {
            h264_idr(pts_us, true)
        } else {
            h264_p(pts_us, (i % 255) as u8)
        };
        worker.video(frame, false);
    }

    let (tx, rx) = sync_channel(1);
    worker.stop_recording(Some(Reply::Api(tx)));
    let summary = match rx.recv().unwrap() {
        Answer::Saved(summary) => summary,
        other => panic!("expected saved recording, got {other:?}"),
    };
    let mp4_path = crate::dvr_store::video_path(&dir, &summary.id);
    let mp4 = std::fs::read(&mp4_path).unwrap();
    assert_eq!(summary.size_bytes, mp4.len() as u64);
    assert!(summary.duration_ms >= 4_900 && summary.duration_ms <= 5_100);
    let found = butterpollo_media_policy::dvr::salvage(&mut std::io::Cursor::new(&mp4)).unwrap();
    assert_eq!(found.valid_len, mp4.len() as u64);
    assert_eq!(found.fragments, 3);
}

#[test]
fn background_recording_writer_quota_failure_preserves_prior_fragment_and_reports_error() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("bg-rec-quota");
    let dir = root.0.join("clips");
    // Allow init (~1 KB) + first fragment (~2.5 KB) while tripping on the second fragment.
    let quota_limit = 4_096;
    let shared = Shared::new("dvr-bg-quota", "Game".into(), 60, dir.clone(), quota_limit);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));

    // Push ~100 frames with ~60 B payload each across 5 seconds so fragment 1 fits (< 4 KiB)
    // and fragment 2 exceeds quota_limit.
    for i in 0..150u64 {
        let pts_us = i * 33_333;
        let frame = if i == 0 {
            h264_idr(pts_us, true)
        } else {
            let mut data = vec![0, 0, 0, 1, 0x41, 0x9a];
            data.resize(40, (i % 251) as u8);
            VideoFrame::new(pts_us, false, data)
        };
        worker.video(frame, false);
        // Let the background writer process fragment writes promptly.
        if i == 62 || i == 125 {
            std::thread::sleep(Duration::from_millis(50));
            worker.tick(Instant::now());
        }
    }
    // Poll briefly until the background writer reports QuotaExceeded and stops the recording.
    for _ in 0..40 {
        if worker.recording.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        worker.tick(Instant::now());
    }
    assert!(
        worker.recording.is_none(),
        "recording should stop on quota error"
    );
    assert_eq!(worker.state(), (State::Error, Reason::QuotaExceeded));

    // Verify the first written fragment was cleanly preserved as a playable MP4 clip.
    let saved = crate::dvr_store::list(&dir);
    assert_eq!(saved.len(), 1, "first fragment must be salvaged cleanly");
    let mp4 = std::fs::read(crate::dvr_store::video_path(&dir, &saved[0].id)).unwrap();
    let found = butterpollo_media_policy::dvr::salvage(&mut std::io::Cursor::new(&mp4)).unwrap();
    assert_eq!(found.valid_len, mp4.len() as u64);
    assert_eq!(found.fragments, 1);
}

#[test]
fn tail_drop_discontinuity_fires_once_and_does_not_repeat_on_subsequent_audio_or_ticks() {
    let f = crate::state::test_support::Fixture::new();
    let s = f.session(f.client(u32::MAX), Role::Stream);
    let receiver = s.dvr.arm().unwrap();
    let shared = Shared::new(
        "dvr-tail-once",
        "Game".into(),
        60,
        std::env::temp_dir(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Arc::downgrade(&s), shared, limits);
    let t0 = worker.origin + Duration::from_millis(1_000);
    let at = |ms: u64| t0 + Duration::from_millis(ms);

    // Fill the tap channel (seq 0..CAPACITY) and drop one video unit at the tail.
    s.dvr.video(
        (*h264_idr(0, true).data).clone(),
        TapUnit::Whole,
        true,
        at(0),
        false,
    );
    for i in 1..butterpollo_session::session::dvr_tap::CAPACITY {
        s.dvr.video(
            (*h264_p(0, i as u8).data).clone(),
            TapUnit::Whole,
            false,
            at(i as u64 * 10),
            false,
        );
    }
    s.dvr.video(
        (*h264_p(0, 0xee).data).clone(),
        TapUnit::Whole,
        false,
        at(5_000),
        false,
    );
    assert_eq!(s.dvr.video_drops(), 1);

    let drops_before = s.dvr.video_drops();
    for item in receiver.try_iter() {
        worker.take(item);
    }
    assert_eq!(worker.video_drops_seen, 0);
    assert_eq!(worker.tail_drops_handled, 0);

    // First drained check handles the tail drop once, putting the ring into awaiting-keyframe.
    worker.check_drops(true, drops_before);
    assert_eq!(worker.tail_drops_handled, 1);
    assert!(matches!(
        worker.ring.push_video(&worker.info, h264_p(6_000_000, 1)),
        Pushed::AwaitingKeyframe
    ));

    // Re-open the ring with a synthetic IDR (leaving video_drops_seen == 0 < video_drops == 1)
    // and push a partial slice so any repeated tail-drop discontinuity or slices.reset() would
    // be immediately observable.
    worker.video(h264_idr(6_010_000, true), false);
    assert!(
        worker
            .slices
            .push(
                UnitKind::Slice { index: 0 },
                false,
                6_020_000,
                vec![0, 0, 0, 1, 0x41]
            )
            .is_none()
    );

    // Subsequent audio packets and idle ticks with the same drop count must NOT re-trigger
    // discontinuity() or slices.reset().
    for i in 0..5u64 {
        s.dvr.audio(&[0xFC], at(6_020 + i * 20), i * 960, 1920);
        let drops_before = s.dvr.video_drops();
        for item in receiver.try_iter() {
            worker.take(item);
        }
        worker.check_drops(true, drops_before);
    }
    assert_eq!(worker.tail_drops_handled, 1);
    let completed = worker
        .slices
        .push(
            UnitKind::Last { index: 1 },
            false,
            6_020_000,
            vec![0x9a, 0x22],
        )
        .expect("partial slice must not be wiped by repeated tail-drop checks");
    assert!(!worker.slices.take_discontinuity());
    assert!(matches!(
        worker.ring.push_video(&worker.info, completed),
        Pushed::Stored
    ));
}

#[test]
fn check_drops_pre_drain_guard_prevents_toctou_discontinuity_on_concurrent_drop() {
    let f = crate::state::test_support::Fixture::new();
    let s = f.session(f.client(u32::MAX), Role::Stream);
    let receiver = s.dvr.arm().unwrap();
    let shared = Shared::new(
        "dvr-toctou",
        "Game".into(),
        60,
        std::env::temp_dir(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Arc::downgrade(&s), shared, limits);
    let t0 = worker.origin + Duration::from_millis(1_000);
    let at = |ms: u64| t0 + Duration::from_millis(ms);

    // Read drops_before (0) before draining an IDR.
    let drops_before = s.dvr.video_drops();
    assert_eq!(drops_before, 0);
    s.dvr.video(
        (*h264_idr(0, true).data).clone(),
        TapUnit::Whole,
        true,
        at(0),
        false,
    );
    for item in receiver.try_iter() {
        worker.take(item);
    }

    // Now simulate a concurrent burst that overflows the channel AFTER draining completed
    // (before check_drops runs): live video_drops() becomes 1 while drops_before is still 0.
    for i in 0..=butterpollo_session::session::dvr_tap::CAPACITY {
        s.dvr.video(
            (*h264_p(0, i as u8).data).clone(),
            TapUnit::Whole,
            false,
            at(10 + i as u64 * 10),
            false,
        );
    }
    assert_eq!(s.dvr.video_drops(), 1);

    // Make keyframe cadence due so we also verify the else-branch still requests a keyframe.
    worker.cadence = KeyframeCadence::new(Duration::ZERO);
    worker.check_drops(true, drops_before);

    // Must NOT inject a tail-drop discontinuity for a drop that happened after `drops_before`.
    assert_eq!(worker.tail_drops_handled, 0);
    assert!(
        s.dvr.take_keyframe(),
        "live video_drops > video_drops_seen should still call keyframe_due"
    );
    assert!(matches!(
        worker.ring.push_video(&worker.info, h264_p(1_010_000, 1)),
        Pushed::Stored
    ));
}

#[test]
fn changed_ring_and_quota_settings_apply_live_to_the_running_worker() {
    let f = crate::state::test_support::Fixture::new();
    let shared = Shared::new(
        "dvr-live-limits",
        "Game".into(),
        60,
        std::env::temp_dir(),
        20 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 512 * 1024 * 1024,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared.clone(), limits);
    assert_eq!(shared.capacity_secs(), 60);
    assert_eq!(shared.quota_limit(), 20 << 30);

    {
        let mut config = f.host.config.write().unwrap();
        config.values.insert("dvr_enabled".into(), "true".into());
        config.values.insert("dvr_ring_seconds".into(), "30".into());
        config.values.insert("dvr_quota_gb".into(), "5".into());
        config.values.insert("dvr_max_ram_mb".into(), "256".into());
    }
    worker.config_at -= Duration::from_secs(2);
    assert!(worker.tick(Instant::now()));
    assert_eq!(shared.capacity_secs(), 30);
    assert_eq!(shared.quota_limit(), 5 << 30);
    assert_eq!(worker.ring.limits().max_us, 30_000_000);
    assert_eq!(worker.ring.limits().max_bytes, 256 * 1024 * 1024);
}

#[test]
fn save_clip_counts_a_running_recordings_in_flight_bytes() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("save-inflight");
    let dir = root.0.join("clips");
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    // Quota starts at 0 (only the empty room check at recording start sees it) and is sized
    // below once the recording's in-flight bytes are known.
    let shared = Shared::new("dvr-save-inflight", "Game".into(), 60, dir.clone(), 0);
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared.clone(), limits);
    assert_eq!(worker.start_recording(), Ok(()));
    worker.video(h264_idr(0, true), false);
    for i in 1..5u64 {
        worker.video(h264_p(i * 33_333, i as u8), false);
    }
    assert!(worker.recording.is_some());
    let in_flight = {
        let recording = worker.recording.as_ref().unwrap();
        recording.written() + recording.buffered_bytes()
    };
    let incoming: u64 = {
        let clip = worker.ring.snapshot(60_000_000).unwrap();
        clip.video.iter().map(|f| f.data.len() as u64).sum::<u64>()
            + clip.audio.iter().map(|p| p.data.len() as u64).sum::<u64>()
    };
    assert!(
        in_flight >= 256 && incoming > 0 && incoming <= in_flight,
        "in_flight {in_flight}, incoming {incoming}"
    );
    // Completed manual clip + this save fit the limit on their own; counting the recording's
    // in-flight bytes (which have no listed file yet) they do not.
    let limit = in_flight + incoming + 4096;
    shared.set_live_limits(60, limit);
    let manual_id = "20260101-100000-manual-9999";
    std::fs::write(
        crate::dvr_store::video_path(&dir, manual_id),
        vec![0u8; 4096 + 256],
    )
    .unwrap();
    crate::dvr_store::write_sidecar(
        &dir,
        &rubylight_native_api::dvr::ClipSummary {
            id: manual_id.into(),
            app_title: "Game".into(),
            created_unix_ms: 1,
            kind: ClipKind::Manual,
            container: "mp4".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let (tx, rx) = sync_channel(1);
    worker.save_clip(30, Reply::Api(tx));
    worker.poll_job(true);
    assert!(matches!(
        rx.try_recv(),
        Ok(Answer::Refused(Reason::QuotaExceeded))
    ));
    worker.stop_recording(None);
}

#[test]
fn stopping_a_recording_the_writer_cut_short_answers_failed_not_saved() {
    let f = crate::state::test_support::Fixture::new();
    let root = ScratchDir::new("stop-cut-short");
    let dir = root.0.join("clips");
    let shared = Shared::new("dvr-stop-cut", "Game".into(), 60, dir.clone(), 4_096);
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);
    assert_eq!(worker.start_recording(), Ok(()));
    // Exactly to the second fragment's flush (frame 122), then no more pictures: a later
    // frame would see the writer's error and auto-stop the recording before the stop below.
    // A fragment flushes when a frame's pts is at least 2,000,000us past the first buffered
    // frame's: frame 0 (0us) flushes fragment 1 at frame 61 (61*33_333 = 2,033,313us; frame
    // 60 is only 1,999,980us past it), leaving frame 61 first in fragment 2, which flushes at
    // frame 122 by the same span. Frame 120 is only 1,966,647us past frame 61, so stopping
    // there queues no second fragment for the writer to refuse.
    for i in 0..=122u64 {
        let pts_us = i * 33_333;
        let frame = if i == 0 {
            h264_idr(pts_us, true)
        } else {
            let mut data = vec![0, 0, 0, 1, 0x41, 0x9a];
            data.resize(40, (i % 251) as u8);
            VideoFrame::new(pts_us, false, data)
        };
        worker.video(frame, false);
        if i == 62 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // Wait until the writer thread has refused the second fragment, without any tick: the
    // recording is still up here, so this stop is the one that must not answer Saved.
    for _ in 0..500 {
        if worker
            .recording
            .as_ref()
            .is_some_and(|r| r.error().is_some())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        worker
            .recording
            .as_ref()
            .is_some_and(|r| r.error() == Some(Reason::QuotaExceeded)),
        "writer error should be QuotaExceeded, got {:?}",
        worker.recording.as_ref().map(|r| r.error())
    );
    let (tx, rx) = sync_channel(1);
    worker.stop_recording(Some(Reply::Api(tx)));
    assert!(matches!(
        rx.recv().unwrap(),
        Answer::Failed(Reason::QuotaExceeded)
    ));
    // The salvaged first fragment is still a saved clip on disk.
    assert_eq!(crate::dvr_store::list(&dir).len(), 1);
}

#[test]
fn tap_encoded_owned_moves_frame_buffer_to_ring_without_copying() {
    let f = crate::state::test_support::Fixture::new();
    let s = f.session(
        f.client(u32::MAX),
        butterpollo_session::session::Role::Stream,
    );
    let receiver = s.dvr.arm().unwrap();
    let scratch = ScratchDir::new("zero-copy");
    let shared = Shared::new(
        "dvr-zero-copy",
        "Game".into(),
        60,
        scratch.0.clone(),
        1 << 30,
    );
    let limits = Limits {
        max_us: 60_000_000,
        max_bytes: 1 << 20,
    };
    let mut worker = Worker::new(f.host.clone(), Weak::new(), shared, limits);

    let payload = (*h264_idr(0, true).data).clone();
    let expected_ptr = payload.as_ptr();
    let mut encoded = butterpollo_win_graphics::encoder::Encoded {
        bytes: payload,
        unit: butterpollo_win_graphics::encoder::Unit::Whole,
        idr: true,
        after_invalidation: false,
        ltr_marked: false,
        framing: None,
        presentation: Some(worker.origin + Duration::from_secs(1)),
        ready_at: None,
        latency: None,
        frame_cap_bytes: None,
        frame_cap_target: None,
        reencoded: false,
    };

    crate::stream::dvr::tap_encoded_owned(&s, &mut encoded);
    assert!(encoded.bytes.is_empty());
    let item = receiver.recv().unwrap();
    worker.take(item);

    let clip = worker.ring.snapshot(60_000_000).unwrap();
    assert_eq!(clip.video.len(), 1);
    assert_eq!(clip.video[0].data.as_ptr(), expected_ptr);
}
