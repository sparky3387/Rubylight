//! Multi-slice and scratch-buffer reuse tests for [`FrameNumbers`].
use super::*;

const STREAM: &[u8] = include_bytes!("../fixtures/amf-h264-ltr.bin");

/// The fixture's first parameter sets and IDR, followed by 40 four-slice
/// P-frames built from the fixture's slices with varying trailing bytes.
fn frames() -> Vec<Vec<Vec<u8>>> {
    let nals = units(STREAM);
    let opening = STREAM[..nals[3].0 - 4].to_vec();
    let mut frames: Vec<Vec<Vec<u8>>> = vec![vec![opening]];
    for (frame_idx, &(start, end)) in nals[3..43].iter().enumerate() {
        let slice = &STREAM[start - 4..end];
        let mut slices = Vec::with_capacity(4);
        for slice_idx in 0..4u8 {
            let mut bytes = slice.to_vec();
            bytes.extend_from_slice(&[
                0x10 + slice_idx,
                (frame_idx & 0xFF) as u8,
                0x77,
                0x99,
                (slice_idx.wrapping_mul(31)).wrapping_add(7),
            ]);
            slices.push(bytes);
        }
        frames.push(slices);
    }
    frames
}

#[test]
fn multi_slice_frames_rewrite_into_matches_rewrite_byte_for_byte_and_reuses_scratch() {
    let frames = frames();
    let whole_stream: Vec<u8> = frames
        .iter()
        .flat_map(|slices| slices.iter().flat_map(|s| s.iter().copied()))
        .collect();

    // 1. One-shot `rewrite` wrapper and `rewrite_into` agree byte-for-byte.
    let expected = FrameNumbers::default()
        .rewrite(&whole_stream, 3)
        .unwrap()
        .unwrap();
    let mut whole_out = Vec::new();
    assert_eq!(
        FrameNumbers::default().rewrite_into(&whole_stream, 3, &mut whole_out),
        Ok(true)
    );
    assert_eq!(whole_out, expected);

    // 2. Frame-by-frame (4 slices per buffer), verifying bit-identical output
    //    and stable scratch buffer capacities after warmup.
    let mut numbers = FrameNumbers::default();
    let mut frame_buf = Vec::new();
    let mut by_frame = Vec::new();
    let mut warmup_caps = None;
    for (index, slices) in frames.iter().enumerate() {
        let frame_bytes: Vec<u8> = slices.concat();
        let changed = numbers
            .rewrite_into(&frame_bytes, 3, &mut frame_buf)
            .unwrap();
        assert_eq!(changed, index > 0, "frame {index}");
        if changed {
            by_frame.extend_from_slice(&frame_buf);
        } else {
            assert!(frame_buf.is_empty());
            by_frame.extend_from_slice(&frame_bytes);
        }
        if index == 20 {
            warmup_caps = Some((
                numbers.rbsp.starts.capacity(),
                numbers.rbsp.nals.capacity(),
                numbers.rbsp.edits.capacity(),
                numbers.rbsp.heads.capacity(),
                numbers.rbsp.rbsp.capacity(),
                numbers.rbsp.from.capacity(),
            ));
        }
    }
    assert_eq!(by_frame, expected);
    let caps = warmup_caps.unwrap();
    assert!(caps.0 > 0 && caps.2 > 0 && caps.3 > 0 && caps.4 > 0);
    assert_eq!(numbers.rbsp.starts.capacity(), caps.0);
    assert_eq!(numbers.rbsp.nals.capacity(), caps.1);
    assert_eq!(numbers.rbsp.edits.capacity(), caps.2);
    assert_eq!(numbers.rbsp.heads.capacity(), caps.3);
    assert_eq!(numbers.rbsp.rbsp.capacity(), caps.4);
    assert_eq!(numbers.rbsp.from.capacity(), caps.5);

    // 3. Slice-by-slice, verifying bit-identical output across separate buffers.
    let mut numbers = FrameNumbers::default();
    let mut by_slice = Vec::new();
    for slices in &frames {
        for slice in slices {
            let changed = numbers.rewrite_into(slice, 3, &mut frame_buf).unwrap();
            if changed {
                by_slice.extend_from_slice(&frame_buf);
            } else {
                assert!(frame_buf.is_empty());
                by_slice.extend_from_slice(slice);
            }
        }
    }
    assert_eq!(by_slice, expected);

    // Rewriting with a whole period skipped changes nothing: `false`, empty output.
    assert_eq!(
        FrameNumbers::default().rewrite_into(&expected, 0, &mut frame_buf),
        Ok(false)
    );
    assert!(frame_buf.is_empty());
    // Reversing the skip restores the original stream.
    let mut back = Vec::new();
    assert_eq!(
        FrameNumbers::default().rewrite_into(&expected, 16 - 3, &mut back),
        Ok(true)
    );
    assert_eq!(back, whole_stream);
}

#[test]
fn plan_rewrite_skips_output_when_unchanged_but_tracks_parameter_sets() {
    let frames = frames();
    let opening = frames[0].concat();
    let mut numbers = FrameNumbers::default();
    // Opening parameter sets + IDR with skipped == 0: no edits planned, yet
    // SPS/PPS must still be parsed and recorded.
    assert_eq!(numbers.plan_rewrite(&opening, 0), Ok(false));
    assert!(
        numbers.sps.iter().flatten().any(|&(bits, _)| bits > 0),
        "SPS must be recorded even when no rewrite is planned"
    );
    assert!(
        numbers.pps.iter().any(Option::is_some),
        "PPS must be recorded even when no rewrite is planned"
    );
    // Every P-frame with skipped == 0 plans no edits; each still parses its
    // slice against the tracked parameter sets instead of erroring.
    for (index, slices) in frames[1..].iter().enumerate() {
        let frame_bytes = slices.concat();
        assert_eq!(
            numbers.plan_rewrite(&frame_bytes, 0),
            Ok(false),
            "unchanged P-frame {index}"
        );
        let mut out = vec![0xEE; 7];
        numbers.apply_planned_into(&frame_bytes, &mut out).unwrap();
        assert!(out.is_empty(), "P-frame {index}");
    }
    // With a non-zero skip, the tracked parameter sets from the unchanged
    // opening frame let the next P-frame plan a renumbering.
    let mut renumbered = FrameNumbers::default();
    assert_eq!(renumbered.plan_rewrite(&opening, 3), Ok(false));
    let p_frame = frames[1].concat();
    assert_eq!(renumbered.plan_rewrite(&p_frame, 3), Ok(true));
}

#[test]
fn plan_rewrite_apply_matches_rewrite_and_rewrite_into_byte_for_byte() {
    let frames = frames();
    let whole_stream: Vec<u8> = frames
        .iter()
        .flat_map(|slices| slices.iter().flat_map(|s| s.iter().copied()))
        .collect();

    // Whole-stream single-shot comparison against `rewrite`.
    let expected = FrameNumbers::default()
        .rewrite(&whole_stream, 3)
        .unwrap()
        .unwrap();
    let mut planned = FrameNumbers::default();
    assert_eq!(planned.plan_rewrite(&whole_stream, 3), Ok(true));
    let mut out = vec![0xEE; 11];
    planned.apply_planned_into(&whole_stream, &mut out).unwrap();
    assert_eq!(out, expected);

    // Frame-by-frame comparison against `rewrite_into`, including unchanged
    // frames where both leave output empty.
    let mut rewrite_numbers = FrameNumbers::default();
    let mut plan_numbers = FrameNumbers::default();
    let mut by_frame = Vec::new();
    for (index, slices) in frames.iter().enumerate() {
        let frame_bytes = slices.concat();
        let mut rewritten = vec![0xDD; 5];
        let changed = rewrite_numbers
            .rewrite_into(&frame_bytes, 3, &mut rewritten)
            .unwrap();
        assert_eq!(rewritten.is_empty(), !changed, "frame {index}");
        let planned_changed = plan_numbers.plan_rewrite(&frame_bytes, 3).unwrap();
        assert_eq!(planned_changed, changed, "frame {index}");
        let mut planned_out = vec![0xCC; 9];
        plan_numbers
            .apply_planned_into(&frame_bytes, &mut planned_out)
            .unwrap();
        if changed {
            assert_eq!(planned_out, rewritten, "frame {index}");
            by_frame.extend_from_slice(&rewritten);
        } else {
            assert!(planned_out.is_empty(), "frame {index}");
            by_frame.extend_from_slice(&frame_bytes);
        }
    }
    assert_eq!(by_frame, expected);

    // Slice-by-slice comparison too.
    let mut rewrite_numbers = FrameNumbers::default();
    let mut plan_numbers = FrameNumbers::default();
    for slices in &frames {
        for slice in slices {
            let mut rewritten = vec![0xAB; 3];
            let changed = rewrite_numbers
                .rewrite_into(slice, 3, &mut rewritten)
                .unwrap();
            let planned_changed = plan_numbers.plan_rewrite(slice, 3).unwrap();
            assert_eq!(planned_changed, changed);
            let mut planned_out = vec![0xCD; 4];
            plan_numbers
                .apply_planned_into(slice, &mut planned_out)
                .unwrap();
            assert_eq!(planned_out, rewritten);
        }
    }
}
