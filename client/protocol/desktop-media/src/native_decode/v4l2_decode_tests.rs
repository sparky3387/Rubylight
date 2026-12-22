//! Cross-platform unit tests for the native V4L2 M2M decoder (`native_decode/v4l2_decode.rs`).

use super::*;

fn fourcc_text(code: u32) -> [u8; 4] {
    code.to_le_bytes()
}

#[test]
fn encoded_and_capture_fourccs_follow_codec_and_bit_depth() {
    assert_eq!(encoded_fourcc(Codec::H264), Some(fourcc(b"H264")));
    assert_eq!(encoded_fourcc(Codec::Hevc), Some(fourcc(b"HEVC")));
    assert_eq!(encoded_fourcc(Codec::Av1), None);
    assert_eq!(capture_fourcc(8), Some(fourcc(b"NV12")));
    assert_eq!(capture_fourcc(10), Some(fourcc(b"P010")));
    assert_eq!(capture_fourcc(12), None);
    assert_eq!(fourcc_text(PIX_FMT_NV12), *b"NV12");
    assert_eq!(fourcc_text(PIX_FMT_P010), *b"P010");
}

#[test]
fn h264_profile_and_level_controls_match_the_uapi_enums() {
    assert_eq!(h264_profile_control(66, false), Some(0));
    assert_eq!(h264_profile_control(66, true), Some(1));
    assert_eq!(h264_profile_control(77, false), Some(2));
    assert_eq!(h264_profile_control(88, false), Some(3));
    assert_eq!(h264_profile_control(100, false), Some(4));
    assert_eq!(h264_profile_control(110, false), Some(5));
    assert_eq!(h264_profile_control(122, false), Some(6));
    assert_eq!(h264_profile_control(999, false), None);
    // 1.0, 1b, 1.1, 1.2, 1.3, 2.0, 2.1, 2.2, 3.0, 3.1, 3.2, 4.0, 4.1, 4.2, 5.0, 5.1, 5.2, 6.0, 6.1
    for (level_idc, want) in [
        (10, 0),
        (9, 1),
        (11, 2),
        (20, 5),
        (30, 8),
        (42, 13),
        (52, 16),
        (61, 18),
    ] {
        assert_eq!(
            h264_level_control(level_idc),
            Some(want),
            "level {level_idc}"
        );
    }
    assert_eq!(h264_level_control(99), None);
}

#[test]
fn hevc_profile_and_level_controls_match_the_uapi_enums() {
    assert_eq!(hevc_profile_control(1), Some(0), "Main");
    assert_eq!(hevc_profile_control(3), Some(1), "Main Still Picture");
    assert_eq!(hevc_profile_control(2), Some(2), "Main 10");
    assert_eq!(
        hevc_profile_control(4),
        None,
        "range extensions have no V4L2 value here"
    );
    for (level_idc, want) in [
        (30, 0),
        (60, 1),
        (63, 2),
        (90, 3),
        (120, 5),
        (123, 6),
        (156, 9),
        (186, 12),
    ] {
        assert_eq!(
            hevc_level_control(level_idc),
            Some(want),
            "level {level_idc}"
        );
    }
    assert_eq!(hevc_level_control(121), None);
}

#[test]
fn capture_buffer_count_clamps_refs_plus_two() {
    assert_eq!(capture_buffer_count(0), 4);
    assert_eq!(capture_buffer_count(2), 4);
    assert_eq!(capture_buffer_count(4), 6);
    assert_eq!(capture_buffer_count(9), 11);
    assert_eq!(capture_buffer_count(32), 16, "clamped");
    assert_eq!(
        capture_buffer_count(u32::MAX),
        16,
        "saturating, not overflowing"
    );
}

#[test]
fn dmabuf_layers_split_one_plane_and_keep_two_plane_objects() {
    let one = [PlaneLayout {
        offset: 0,
        stride: 2048,
        size: 2048 * 1088 * 3 / 2,
    }];
    let layers = dmabuf_layers(PIX_FMT_NV12, &one, 1088).unwrap();
    assert_eq!(
        layers[0],
        DmabufLayer {
            drm_format: DRM_FORMAT_R8,
            object: 0,
            offset: 0,
            pitch: 2048
        }
    );
    assert_eq!(
        layers[1],
        DmabufLayer {
            drm_format: DRM_FORMAT_GR88,
            object: 0,
            offset: 2048 * 1088,
            pitch: 2048
        }
    );

    let two = [
        PlaneLayout {
            offset: 0,
            stride: 3840,
            size: 3840 * 1088,
        },
        PlaneLayout {
            offset: 0,
            stride: 3840,
            size: 3840 * 544,
        },
    ];
    let layers = dmabuf_layers(PIX_FMT_P010, &two, 1088).unwrap();
    assert_eq!(layers[0].drm_format, DRM_FORMAT_R16);
    assert_eq!(layers[1].drm_format, DRM_FORMAT_GR32);
    assert_eq!(layers[1].object, 1);

    assert_eq!(dmabuf_layers(fourcc(b"YUYV"), &one, 1088), None);
    assert_eq!(dmabuf_layers(PIX_FMT_NV12, &[], 1088), None);
}

#[test]
fn the_ledger_never_requeues_a_leased_buffer_or_double_releases() {
    let mut ledger = CaptureLedger::new(3);
    assert_eq!(ledger.free_count(), 3);
    assert!(ledger.mark_queued(0).is_ok());
    assert!(ledger.mark_queued(1).is_ok());
    assert_eq!(
        ledger.mark_queued(0),
        Err(BufferState::InDriver),
        "double queue refused"
    );
    assert!(ledger.mark_leased(0).is_ok());
    assert_eq!(
        ledger.release(1),
        Err(BufferState::InDriver),
        "cannot release an unleased buffer"
    );
    assert_eq!(ledger.in_driver_count(), 1);
    assert_eq!(ledger.leased_count(), 1);
    assert!(ledger.release(0).is_ok());
    assert_eq!(
        ledger.release(0),
        Err(BufferState::Free),
        "double release refused"
    );
    assert!(
        ledger.mark_queued(0).is_ok(),
        "released buffer queues again"
    );
    assert_eq!(ledger.state(9), None);
    assert_eq!(ledger.mark_queued(9), Err(BufferState::Free));
}

#[test]
fn mark_leased_failure_never_requeues_a_leased_buffer() {
    let mut ledger = CaptureLedger::new(2);
    // Driver/desync hands back an already-leased index: the second lease fails and
    // changes nothing, and the caller must not release/requeue under the live lease.
    assert!(ledger.mark_queued(0).is_ok());
    assert!(ledger.mark_leased(0).is_ok());
    assert_eq!(ledger.mark_leased(0), Err(BufferState::Leased));
    assert_eq!(
        ledger.state(0),
        Some(BufferState::Leased),
        "a failed second lease changes no state"
    );
    assert_eq!(
        mark_leased_failure_action(ledger.state(0)),
        MarkLeasedFailureAction::KeepOutOfDriver,
        "a leased buffer is never requeued on this path"
    );
    assert_eq!(ledger.leased_count(), 1);

    // A `Free` buffer (never queued) fails the lease the other way: no lease owns
    // it, so the caller requeues it and the ledger half of that QBUF marks it queued.
    assert_eq!(ledger.mark_leased(1), Err(BufferState::Free));
    assert_eq!(ledger.state(1), Some(BufferState::Free));
    assert_eq!(
        mark_leased_failure_action(ledger.state(1)),
        MarkLeasedFailureAction::Requeue,
        "a free buffer still requeues so the ring does not shrink"
    );
    assert!(
        ledger.mark_queued(1).is_ok(),
        "the requeued free buffer queues again"
    );

    // Every other state is handled explicitly by keeping the buffer out of the driver.
    assert_eq!(
        mark_leased_failure_action(Some(BufferState::InDriver)),
        MarkLeasedFailureAction::KeepOutOfDriver
    );
    assert_eq!(
        mark_leased_failure_action(ledger.state(9)),
        MarkLeasedFailureAction::KeepOutOfDriver,
        "out of range keeps out (already refused earlier in dequeue)"
    );
}

#[test]
fn a_capture_buffer_requeues_only_when_its_last_lease_drops() {
    // Single lease (the upload_take path): the drop requeues.
    assert_eq!(lease_count_after_drop(1), (0, true));
    // Retained dup lease (the non-take upload() path): the first drop must NOT
    // requeue under the bound texture; the last drop must.
    assert_eq!(lease_count_after_drop(2), (1, false));
    assert_eq!(lease_count_after_drop(3), (2, false));
    // No registered lease (error paths that never created one): legacy requeue.
    assert_eq!(lease_count_after_drop(0), (0, true));
}

#[test]
fn decoder_classification_matches_the_ffmpeg_probe_caps() {
    // V4L2_CAP_VIDEO_M2M_MPLANE | V4L2_CAP_STREAMING, as the fake driver in
    // ffmpeg-patches/v4l2-p010-test.c answers QUERYCAP.
    assert!(is_decoder_caps(0x0000_4000 | 0x0400_0000));
    assert!(
        is_decoder_caps(0x0000_1000 | 0x0000_2000),
        "capture+output MPLANE"
    );
    assert!(
        !is_decoder_caps(0x0000_1000),
        "capture alone is a camera, not a decoder"
    );
    assert_eq!(
        effective_caps(0x8000_0000, 0x4000),
        0x4000,
        "DEVICE_CAPS selects device_caps"
    );
    assert_eq!(effective_caps(0x4000, 0), 0x4000);
}

#[test]
fn session_params_validate_codec_chroma_depth_and_size() {
    let mut params = CodecParams {
        codec: Codec::Hevc,
        profile_idc: 1,
        level_idc: 120,
        chroma_format_idc: 1,
        bit_depth_luma: 8,
        bit_depth_chroma: 8,
        coded_width: 1920,
        coded_height: 1080,
        display_width: 1920,
        display_height: 1080,
        max_num_ref_frames: 4,
        h264: None,
    };
    assert!(params_ok(&params).is_ok());
    params.codec = Codec::Av1;
    assert!(params_ok(&params).is_err());
    params.codec = Codec::H264;
    params.chroma_format_idc = 3;
    assert!(SessionParams::h264(&params).is_err(), "4:4:4 does not open");
    params.chroma_format_idc = 1;
    params.bit_depth_luma = 12;
    assert!(params_ok(&params).is_err(), "12-bit has no capture fourcc");
    params.bit_depth_luma = 10;
    params.coded_height = 0;
    assert!(params_ok(&params).is_err());
}

fn params_ok(params: &CodecParams) -> Result<()> {
    SessionParams {
        codec: params.codec,
        profile_control: None,
        level_control: None,
        coded_width: params.coded_width,
        coded_height: params.coded_height,
        display_width: params.display_width,
        display_height: params.display_height,
        bit_depth_luma: params.bit_depth_luma,
        max_num_ref_frames: params.max_num_ref_frames,
    }
    .validate()
    .map(|_| ())
}

#[test]
fn source_change_is_any_capture_format_mismatch() {
    let expected = CaptureFormatSnapshot {
        width: 1920,
        height: 1080,
        pixelformat: PIX_FMT_NV12,
        num_planes: 2,
        planes: [
            (1920, 1920 * 1080),
            (1920, 1920 * 540),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ],
    };
    assert!(!capture_format_changed(&expected, &expected));
    let mut moved = expected;
    moved.width = 1280;
    moved.height = 720;
    assert!(
        capture_format_changed(&expected, &moved),
        "resolution moved"
    );
    let mut moved = expected;
    moved.pixelformat = PIX_FMT_P010;
    assert!(capture_format_changed(&expected, &moved), "bit depth moved");
    let mut moved = expected;
    moved.planes[0].0 = 2048;
    assert!(
        capture_format_changed(&expected, &moved),
        "stride moved at identical dimensions"
    );
    let mut moved = expected;
    moved.planes[1].1 = 1920 * 544;
    assert!(
        capture_format_changed(&expected, &moved),
        "plane size moved at identical dimensions"
    );
    let mut moved = expected;
    moved.num_planes = 1;
    assert!(
        capture_format_changed(&expected, &moved),
        "plane count moved"
    );
    assert!(
        capture_format_changed(&expected, &CaptureFormatSnapshot::default()),
        "a zeroed read-back is a change, not a match"
    );
}

#[test]
fn capture_s_fmt_validation_latches_only_the_requested_layout() {
    // The driver aligned the height and split the planes; the returned values latch,
    // and garbage past `num_planes` drops out of the snapshot.
    let returned = CaptureFormatSnapshot {
        width: 1920,
        height: 1088,
        pixelformat: PIX_FMT_NV12,
        num_planes: 2,
        planes: [
            (2048, 2048 * 1088),
            (2048, 2048 * 544),
            (9, 9),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ],
    };
    let accepted = validated_capture_format(PIX_FMT_NV12, returned).unwrap();
    assert_eq!(
        (accepted.width, accepted.height),
        (1920, 1088),
        "returned size latches"
    );
    assert_eq!(
        accepted.planes[2],
        (0, 0),
        "slots past num_planes are zeroed"
    );

    let one_plane = CaptureFormatSnapshot {
        num_planes: 1,
        pixelformat: PIX_FMT_P010,
        width: 1280,
        height: 720,
        planes: [
            (2560, 2560 * 720 * 3 / 2),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ],
    };
    assert!(validated_capture_format(PIX_FMT_P010, one_plane).is_ok());

    let mut refused = returned;
    refused.pixelformat = PIX_FMT_P010;
    assert!(
        matches!(
            validated_capture_format(PIX_FMT_NV12, refused),
            Err(V4l2DecodeError::Unsupported(_))
        ),
        "a substituted pixelformat refuses"
    );
    let mut refused = returned;
    refused.width = 0;
    assert!(
        validated_capture_format(PIX_FMT_NV12, refused).is_err(),
        "zero width refuses"
    );
    let mut refused = returned;
    refused.height = 0;
    assert!(
        validated_capture_format(PIX_FMT_NV12, refused).is_err(),
        "zero height refuses"
    );
    let mut refused = returned;
    refused.num_planes = 0;
    assert!(
        validated_capture_format(PIX_FMT_NV12, refused).is_err(),
        "zero planes refuse"
    );
    let mut refused = returned;
    refused.num_planes = 3;
    assert!(
        validated_capture_format(PIX_FMT_NV12, refused).is_err(),
        "three planes refuse"
    );
    let mut refused = returned;
    refused.planes[1].1 = 0;
    assert!(
        validated_capture_format(PIX_FMT_NV12, refused).is_err(),
        "a zero-size plane refuses"
    );
}

#[test]
fn flush_resets_every_buffer_but_the_leased_ones() {
    let mut ledger = CaptureLedger::new(4);
    for index in 0..4 {
        assert!(ledger.mark_queued(index).is_ok());
    }
    assert!(ledger.mark_leased(1).is_ok());
    assert!(ledger.mark_leased(3).is_ok());
    assert_eq!(
        ledger.reset_unleased(),
        2,
        "the two driver-owned buffers reset"
    );
    assert_eq!(ledger.free_count(), 2);
    assert_eq!(
        ledger.leased_count(),
        2,
        "shown pictures keep their buffers"
    );
    assert_eq!(ledger.state(1), Some(BufferState::Leased));
    assert!(
        ledger.mark_queued(0).is_ok(),
        "a reset buffer queues again after STREAMON"
    );
    assert_eq!(
        ledger.reset_unleased(),
        2,
        "re-flushing already-free buffers still counts them free"
    );
}

#[test]
fn dmabuf_descriptor_carries_the_lease_planes_and_layers() {
    // One-plane NV12: both layers in object 0, chroma after the luma rows.
    let one = [(
        7,
        PlaneLayout {
            offset: 0,
            stride: 2048,
            size: 2048 * 1088 * 3 / 2,
        },
    )];
    let descriptor = dmabuf_descriptor(PIX_FMT_NV12, &one, 1920, 1080, 1088).unwrap();
    assert_eq!(descriptor.fourcc, PIX_FMT_NV12);
    assert_eq!((descriptor.width, descriptor.height), (1920, 1080));
    assert_eq!(descriptor.num_objects, 1);
    assert_eq!(descriptor.objects[0].fd, 7);
    assert_eq!(
        crate::dmabuf::check_nv12_layers(&descriptor),
        Ok(()),
        "the EGL importer takes this descriptor"
    );
    assert_eq!(descriptor.layers[1].offset[0], 2048 * 1088);

    // Two-plane P010: one object per plane, R16/GR32 layers (the importer still
    // refuses those layers today; the descriptor conversion itself is faithful).
    let two = [
        (
            8,
            PlaneLayout {
                offset: 0,
                stride: 3840,
                size: 3840 * 1088,
            },
        ),
        (
            9,
            PlaneLayout {
                offset: 0,
                stride: 3840,
                size: 3840 * 544,
            },
        ),
    ];
    let descriptor = dmabuf_descriptor(PIX_FMT_P010, &two, 1920, 1080, 1088).unwrap();
    assert_eq!(descriptor.num_objects, 2);
    assert_eq!((descriptor.objects[0].fd, descriptor.objects[1].fd), (8, 9));
    assert_eq!(descriptor.layers[0].drm_format, DRM_FORMAT_R16);
    assert_eq!(descriptor.layers[1].object_index[0], 1);
    assert!(
        crate::dmabuf::check_nv12_layers(&descriptor).is_err(),
        "P010 layers are not imported yet"
    );

    assert!(dmabuf_descriptor(fourcc(b"YUYV"), &one, 1920, 1080, 1088).is_none());
    assert!(dmabuf_descriptor(PIX_FMT_NV12, &[], 1920, 1080, 1088).is_none());
}

#[test]
fn lease_plane_layout_propagates_dqbuf_data_offset() {
    let base = PlaneLayout {
        offset: 0,
        stride: 2048,
        size: 2048 * 1088 * 3 / 2 + 4096,
    };
    let shifted = lease_plane_layout(base, 4096).unwrap();
    assert_eq!(shifted.offset, 4096);
    assert_eq!(shifted.stride, 2048);
    assert_eq!(shifted.size, base.size);
    let layers = dmabuf_layers(PIX_FMT_NV12, &[shifted], 1088).unwrap();
    assert_eq!(layers[0].offset, 4096);
    assert_eq!(layers[1].offset, 4096 + 2048 * 1088);
    assert_eq!(lease_plane_layout(base, base.size), None);
}

#[test]
fn video_node_enumeration_finds_high_numbered_nodes_in_numeric_order() {
    assert_eq!(parse_video_device_index("video0"), Some(0));
    assert_eq!(parse_video_device_index("video19"), Some(19));
    assert_eq!(parse_video_device_index("video32"), Some(32));
    assert_eq!(parse_video_device_index("video"), None);
    assert_eq!(parse_video_device_index("video-1"), None);
    assert_eq!(parse_video_device_index("media0"), None);

    let unique = format!(
        "nightjar-v4l2-probe-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    );
    let dir = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in [
        "video32",
        "video2",
        "video19",
        "video10",
        "video0",
        "media0",
        "v4l-subdev0",
    ] {
        std::fs::write(dir.join(name), b"").unwrap();
    }
    let paths = video_device_paths_in(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    let names: Vec<&str> = paths
        .iter()
        .map(|p| {
            std::path::Path::new(p)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        })
        .collect();
    assert_eq!(
        names,
        vec!["video0", "video2", "video10", "video19", "video32"]
    );
}

#[test]
fn remaining_poll_ms_tracks_deadline_across_retries() {
    let now = std::time::Instant::now();
    let deadline = now + std::time::Duration::from_millis(50);
    assert_eq!(remaining_poll_ms(Some(deadline), now, 50), Some(50));
    assert_eq!(
        remaining_poll_ms(
            Some(deadline),
            now + std::time::Duration::from_millis(20),
            50
        ),
        Some(30)
    );
    assert_eq!(remaining_poll_ms(Some(deadline), deadline, 50), None);
    assert_eq!(remaining_poll_ms(None, now, 0), Some(0));
    assert_eq!(remaining_poll_ms(None, now, -1), Some(-1));
}

#[test]
fn empty_last_capture_buffer_requires_last_flag_and_zero_bytesused() {
    assert!(is_empty_last_capture_buffer(BUF_FLAG_LAST, [0, 0]));
    assert!(!is_empty_last_capture_buffer(BUF_FLAG_LAST, [4096, 2048]));
    assert!(!is_empty_last_capture_buffer(BUF_FLAG_LAST, [0, 1]));
    assert!(!is_empty_last_capture_buffer(0, [0, 0]));
}
