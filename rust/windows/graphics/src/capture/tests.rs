//! Unit tests for capture target switching, snapshot backpressure, adapter filtering,
//! timestamp conversion, frame-pool selection, and backend fallback policy.

use super::*;
use butterpollo_media_policy::RecordedWarnings;

#[test]
fn a_target_change_on_the_same_display_keeps_the_capture_device() {
    let display = r"\\.\DISPLAY3";
    // The app's window found, minimised and restored on the stream's display.
    assert!(switches_in_place(
        display, display, true, "wgc", false, false
    ));
    assert!(switches_in_place(
        display, display, false, "wgc", false, false
    ));
    assert!(switches_in_place(
        display,
        r"\\.\display3",
        false,
        "auto",
        false,
        false
    ));
    // A window opens with WGC whatever the display's backend.
    assert!(switches_in_place(
        display, display, true, "ddx", false, false
    ));
    // Everything else gets a capture on a new device.
    assert!(!switches_in_place(
        display,
        r"\\.\DISPLAY4",
        true,
        "wgc",
        false,
        false
    ));
    assert!(!switches_in_place("", "", false, "wgc", false, false));
    assert!(
        !switches_in_place(display, display, true, "wgc", true, false),
        "WGC helper"
    );
    for kind in ["ddx", "dxgi", "dda", "amd"] {
        assert!(
            !switches_in_place(display, display, false, kind, false, false),
            "{kind}"
        );
    }
    assert!(
        !switches_in_place(display, display, false, "wgc", false, true),
        "frame push"
    );
}

#[test]
fn snapshot_backpressure_keeps_final_native_update_until_consumers_release_space() -> Result<()> {
    use std::{collections::VecDeque, sync::Arc};
    // Shared capture supports more consumers than the bounded snapshot pool.
    // Model consumers holding distinct earlier frames while their senders lag.
    let textures: Vec<_> = (0..GPU_SNAPSHOT_CAPACITY).map(Arc::new).collect();
    let mut consumers = textures.clone();
    let mut native = VecDeque::from([GPU_SNAPSHOT_CAPACITY]);
    let mut acquisitions = 0;
    for _ in 0..3 {
        let image = acquire_snapshot_frame(snapshot_capacity(&textures), || {
            acquisitions += 1;
            Ok(native.pop_front())
        })?;
        assert_eq!(image, None);
    }
    assert_eq!(acquisitions, 0);
    assert_eq!(native.len(), 1);

    // There is no subsequent desktop event to rescue a discarded final frame.
    consumers.pop();
    let image = acquire_snapshot_frame(snapshot_capacity(&textures), || {
        acquisitions += 1;
        Ok(native.pop_front())
    })?;
    assert_eq!(image, Some(GPU_SNAPSHOT_CAPACITY));
    assert_eq!(acquisitions, 1);
    assert!(native.is_empty());
    assert_eq!(textures.len(), GPU_SNAPSHOT_CAPACITY);
    assert_eq!(
        consumers.iter().map(|image| **image).collect::<Vec<_>>(),
        (0..GPU_SNAPSHOT_CAPACITY - 1).collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn pending_wgc_snapshot_keeps_only_the_newest_update_and_its_timestamp() -> Result<()> {
    use std::sync::Arc;
    let textures: Vec<_> = (0..GPU_SNAPSHOT_CAPACITY).map(Arc::new).collect();
    let mut consumers = textures.clone();
    let first = Instant::now();
    let last = first + Duration::from_millis(8);
    let mut held = Some((1, first));
    assert!(acquire_snapshot_frame(snapshot_capacity(&textures), || Ok(held.take()))?.is_none());
    assert_eq!(held.replace((2, last)), Some((1, first)));
    assert!(acquire_snapshot_frame(snapshot_capacity(&textures), || Ok(held.take()))?.is_none());
    consumers.pop();
    assert_eq!(
        acquire_snapshot_frame(snapshot_capacity(&textures), || Ok(held.take()))?,
        Some((2, last))
    );
    assert!(held.is_none());
    Ok(())
}

#[test]
fn snapshot_capacity_can_reclaim_the_desktop_cache_without_overwriting_consumers() {
    use std::sync::Arc;
    let textures: Vec<_> = (0..GPU_SNAPSHOT_CAPACITY).map(Arc::new).collect();
    let consumers = textures[..GPU_SNAPSHOT_CAPACITY - 1].to_vec();
    let mut cached = Some(textures.last().unwrap().clone());
    assert!(!snapshot_capacity(&textures));
    // DDX may be the only remaining reader of its cached desktop.
    cached.take();
    assert!(snapshot_capacity(&textures));
    assert!(consumers.iter().all(|image| Arc::strong_count(image) == 2));
    assert!(snapshot_capacity(&textures[..GPU_SNAPSHOT_CAPACITY - 1]));
}

#[test]
fn available_snapshot_does_not_swallow_native_acquisition_failures() {
    let error = acquire_snapshot_frame::<()>(true, || bail!("capture access lost")).unwrap_err();
    assert_eq!(error.to_string(), "capture access lost");
}

#[test]
fn snapshot_backpressure_uses_the_normal_poll_instead_of_an_expired_deadline() {
    let now = Instant::now();
    let expired = now - Duration::from_millis(8);
    let poll = now + Duration::from_micros(500);
    // This is the capture worker's deadline selection. Holding the last WGC
    // update must not turn bounded backpressure into a busy loop.
    let blocked = snapshot_publication_deadline(false, Some(expired));
    assert_eq!(blocked.unwrap_or(poll).min(poll), poll);
    assert_eq!(
        snapshot_publication_deadline(true, Some(expired)),
        Some(expired)
    );
    assert_eq!(snapshot_publication_deadline(true, None), None);
}

#[test]
fn basic_render_driver_is_not_hardware_even_without_the_software_flag() {
    for flags in [0, DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32] {
        let basic = DXGI_ADAPTER_DESC1 {
            VendorId: 0x1414,
            DeviceId: 0x8c,
            Flags: flags,
            ..Default::default()
        };
        assert!(!hardware_adapter(&basic));
        let radeon = DXGI_ADAPTER_DESC1 {
            VendorId: 0x1002,
            ..Default::default()
        };
        let adapters = [basic, radeon];
        assert_eq!(adapters.iter().position(hardware_adapter), Some(1));
        assert!(!adapters[..1].iter().any(hardware_adapter));
    }
}

#[test]
fn hardware_adapter_selection_keeps_other_devices_and_rejects_software() {
    for (vendor, device) in [
        (0x1002, 0x7550),
        (0x10de, 0x2684),
        (0x8086, 0x56a0),
        (0x1414, 0x1234),
    ] {
        let mut desc = DXGI_ADAPTER_DESC1 {
            VendorId: vendor,
            DeviceId: device,
            ..Default::default()
        };
        assert!(hardware_adapter(&desc));
        desc.Flags = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
        assert!(!hardware_adapter(&desc));
    }
}

#[test]
#[ignore = "requires an AMD GPU with AMF H.264, HEVC and AV1 encoding"]
fn headless_hardware_device_encodes_without_a_display_output() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::without_display("", "")?;
    // A PC whose bigger card is NVIDIA's encodes there, not with AMF.
    if !encoder_gpu::is_amd(gpu.vendor) {
        eprintln!(
            "skipped: without a display this PC encodes on {}, not an AMD GPU",
            gpu.display.adapter
        );
        return Ok(());
    }
    assert!(gpu.output.is_none());
    assert!(gpu.display.display_name.is_empty());
    let image = Image {
        width: 640,
        height: 480,
        stride: 2560,
        bytes: vec![128; 640 * 480 * 4],
        captured: Instant::now(),
        pixel: Pixel::Bgra8,
    };
    for codec in 0..=2 {
        let config = butterpollo_media_policy::rtsp::Negotiated {
            width: image.width,
            height: image.height,
            fps: 30,
            bitrate_kbps: 2000,
            codec,
            ..Default::default()
        };
        let mut encoder = crate::amf::Encoder::new_device(&config, gpu.clone())?;
        let mut encoded = false;
        for frame in 0..8 {
            if !encoder
                .encode(&image, frame == 0, config.bitrate_kbps)?
                .is_empty()
            {
                encoded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            encoded,
            "codec {codec} produced no packet without an output"
        );
        eprintln!(
            "{}: codec {codec} encoded without an output",
            gpu.display.adapter
        );
    }
    Ok(())
}

#[test]
fn desktop_duplication_refuses_a_turned_display_rather_than_stream_it_sideways() {
    for upright in [DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_MODE_ROTATION_IDENTITY] {
        duplication_upright(upright, r"\\.\DISPLAY1").unwrap();
    }
    for turned in [
        DXGI_MODE_ROTATION_ROTATE90,
        DXGI_MODE_ROTATION_ROTATE180,
        DXGI_MODE_ROTATION_ROTATE270,
    ] {
        let error = duplication_upright(turned, r"\\.\DISPLAY1")
            .unwrap_err()
            .to_string();
        assert!(error.contains(r"\\.\DISPLAY1 is turned"), "{error}");
        assert!(error.contains("capture = auto or wgc"), "{error}");
    }
}

#[test]
fn a_missing_selected_capture_display_is_an_error_not_the_desktop() {
    let display = |name: &str, primary| Display {
        device_id: format!("id-{name}"),
        display_name: name.into(),
        friendly_name: name.into(),
        width: 2560,
        height: 1440,
        x: 0,
        y: 0,
        primary,
        adapter: String::new(),
        adapter_index: 0,
        output_index: 0,
    };
    let choices = [display("virtual", false), display("physical", true)];
    assert_eq!(
        select_display(&choices, "virtual")
            .unwrap()
            .unwrap()
            .display_name,
        "virtual"
    );
    assert_eq!(
        select_display(&choices, "id-virtual")
            .unwrap()
            .unwrap()
            .display_name,
        "virtual"
    );
    assert!(select_display(&choices[1..], "virtual").is_err());
    assert!(select_display(&[], "virtual").is_err());
    assert_eq!(
        select_display(&choices, "").unwrap().unwrap().display_name,
        "physical"
    );
    assert_eq!(
        select_display(&choices[..1], "")
            .unwrap()
            .unwrap()
            .display_name,
        "virtual"
    );
    assert!(select_display(&[], "").unwrap().is_none());
}

#[test]
fn capture_timestamps_preserve_past_and_future_stamps_without_changing_pacing() {
    let now = Instant::now();
    let frequency = 10_000_000;
    let current = 100_000_000;
    for (offset, expected) in [
        (-10_000, now - Duration::from_millis(1)),
        (0, now),
        (7_900, now + Duration::from_micros(790)),
    ] {
        let (captured, stamp) = qpc_timestamps_at(current + offset, current, frequency, now);
        assert_eq!(stamp, Some(expected));
        assert_eq!(captured, expected.min(now));
    }
}

#[test]
fn capture_timestamps_keep_old_stamp_diagnostics_and_the_two_second_pacing_cutoff() {
    let now = Instant::now();
    for (age, clamped) in [(20_000_000, false), (20_000_001, true), (30_000_000, true)] {
        let expected = now - Duration::from_nanos(age as u64 * 100);
        let (captured, stamp) = qpc_timestamps_at(100_000_000 - age, 100_000_000, 10_000_000, now);
        assert_eq!(stamp, Some(expected));
        assert_eq!(captured, if clamped { now } else { expected });
    }
}

#[test]
fn capture_timestamps_do_not_report_missing_or_invalid_stamps_as_zero_delay() {
    let now = Instant::now();
    for (ticks, current, frequency) in [(0, 100, 10), (-1, 100, 10), (1, 0, 10), (1, 100, 0)] {
        assert_eq!(
            qpc_timestamps_at(ticks, current, frequency, now),
            (now, None)
        );
    }
}

#[test]
fn wgc_ticks_convert_from_100ns_on_other_qpc_frequencies() {
    let now = Instant::now();
    let frequency = 24_000_000;
    assert_eq!(wgc_qpc(10_000_000, frequency), frequency);
    assert_eq!(wgc_qpc(0, frequency), 0);
    assert_eq!(wgc_qpc(-1, frequency), 0);
    assert_eq!(wgc_qpc(i64::MAX, frequency), i64::MAX);
    let stamp = now - Duration::from_micros(125);
    assert_eq!(
        qpc_timestamps_at(wgc_qpc(9_998_750, frequency), frequency, frequency, now),
        (stamp, Some(stamp))
    );
}

#[test]
fn newest_frame_selection_is_bounded_and_preserves_lone_static_updates() -> Result<()> {
    for limit in [1, WGC_FRAME_POOL_CAPACITY] {
        for frames in [vec![], vec![1], vec![1, 2, 3]] {
            let mut pending = std::collections::VecDeque::from(frames.clone());
            let mut acquired = 0;
            let mut checked = Vec::new();
            let mut closed = Vec::new();
            let newest = newest_capture_frame(
                limit,
                || {
                    acquired += 1;
                    Ok(pending.pop_front())
                },
                |frame| {
                    checked.push(*frame);
                    Ok(())
                },
                |frame| {
                    closed.push(frame);
                    Ok(())
                },
            )?;
            let consumed = frames.len().min(limit);
            assert_eq!(acquired, (frames.len() + 1).min(limit));
            assert_eq!(newest, frames[..consumed].last().copied());
            assert_eq!(checked, frames[..consumed]);
            assert_eq!(closed, frames[..consumed.saturating_sub(1)]);
            assert_eq!(pending.into_iter().collect::<Vec<_>>(), frames[consumed..]);
        }
    }
    Ok(())
}

#[test]
fn newest_frame_selection_closes_every_acquired_frame_on_resize() {
    for invalid in [1, 2] {
        let mut acquired = 0;
        let mut closed = Vec::new();
        let error = newest_capture_frame(
            WGC_FRAME_POOL_CAPACITY,
            || {
                acquired += 1;
                Ok(Some(acquired))
            },
            |frame| {
                if *frame == invalid {
                    bail!("capture output dimensions changed");
                }
                Ok(())
            },
            |frame| {
                closed.push(frame);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "capture output dimensions changed");
        assert_eq!(acquired, invalid);
        closed.sort_unstable();
        assert_eq!(closed, (1..=invalid).collect::<Vec<_>>());
    }
}

#[test]
fn newest_frame_selection_preserves_pool_errors_and_closes_a_selected_frame() {
    let mut acquired = 0;
    let mut closed = Vec::new();
    let error = newest_capture_frame(
        WGC_FRAME_POOL_CAPACITY,
        || {
            acquired += 1;
            if acquired == 2 {
                bail!("capture pool lost access");
            }
            Ok(Some(acquired))
        },
        |_| Ok(()),
        |frame| {
            closed.push(frame);
            bail!("frame also failed to close");
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "capture pool lost access");
    assert_eq!(acquired, 2);
    assert_eq!(closed, [1]);
}

#[test]
fn newest_frame_selection_closes_the_replacement_when_superseded_close_fails() {
    let mut acquired = 0;
    let mut closed = Vec::new();
    let error = newest_capture_frame(
        WGC_FRAME_POOL_CAPACITY,
        || {
            acquired += 1;
            Ok(Some(acquired))
        },
        |_| Ok(()),
        |frame| {
            closed.push(frame);
            if frame == 1 {
                bail!("superseded frame failed to close");
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "superseded frame failed to close");
    assert_eq!(acquired, 2);
    assert_eq!(closed, [1, 2]);
}

#[test]
fn wgc_startup_failure_uses_the_same_fallback_as_recovery() {
    let policy = butterpollo_media_policy::framegen::Policy::resolve(
        &Default::default(),
        butterpollo_media_policy::framegen::Rate(60000),
        false,
        "none",
        false,
    )
    .unwrap();
    let mut attempted = Vec::new();
    let warnings = butterpollo_media_policy::RecordedWarnings::default();
    let capture = open_stream_capture(&policy.capture, &warnings, |kind| {
        attempted.push(kind.to_owned());
        match kind {
            "wgc" => bail!("CreateForMonitor: 0x80070424"),
            "ddx" => Ok("working duplication"),
            _ => unreachable!(),
        }
    })
    .unwrap();
    assert_eq!(capture, "working duplication");
    assert_eq!(attempted, ["wgc", "ddx"]);
    let warning = &warnings.snapshot()[0];
    assert_eq!(warning.code, "capture_backend");
    assert!(warning.message.contains("0x80070424"));
    assert!(warning.message.contains("Desktop Duplication"));
    open_stream_capture("wgc", &warnings, |_| Ok(())).unwrap();
    assert!(warnings.snapshot().is_empty());
    open_stream_capture("auto", &warnings, |_| {
        open_stream_capture("wgc", &warnings, |kind| {
            if kind == "wgc" {
                bail!("helper unavailable");
            }
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(warnings.snapshot()[0].code, "capture_backend");

    let error = open_stream_capture::<()>("wgc", &warnings, |kind| match kind {
        "wgc" => bail!("CreateForMonitor: 0x80070424"),
        _ => bail!("DuplicateOutput: access denied"),
    })
    .unwrap_err();
    let detail = format!("{error:#}");
    assert!(detail.contains("0x80070424"));
    assert!(detail.contains("DuplicateOutput: access denied"));

    // When AMD Direct falls back through WGC to Desktop Duplication, the warning
    // must keep naming Desktop Duplication rather than overwriting it with WGC.
    let warnings = RecordedWarnings::default();
    let mut tried = Vec::new();
    open_stream_capture("amd", &warnings, |kind| {
        tried.push(kind.to_owned());
        match kind {
            "amd" => bail!("AMF capture missing"),
            "wgc" => bail!("WGC unavailable"),
            "ddx" => Ok(()),
            other => bail!("unexpected {other}"),
        }
    })
    .unwrap();
    assert_eq!(tried, ["amd", "wgc", "ddx"]);
    let warning = &warnings.snapshot()[0];
    assert_eq!(warning.code, "capture_backend");
    assert!(warning.message.contains("Desktop Duplication"));
    assert!(
        !warning
            .message
            .contains("Capturing with Windows Graphics Capture")
    );
}

#[test]
fn future_wgc_stamps_recover_clean_cadence_without_passing_now() {
    let base = Instant::now() + Duration::from_secs(10);
    let mut filter = wgc::FutureStampFilter::default();
    let mut adjusted = Vec::new();
    let period = Duration::from_nanos(8_333_333);
    let offsets_us: [i64; 6] = [-1500, 1800, -900, 1400, -1700, 1200];
    for frame in 0..80u32 {
        let vblank = base + period * frame;
        let offset = offsets_us[frame as usize % offsets_us.len()];
        let now = if offset >= 0 {
            vblank + Duration::from_micros(offset as u64)
        } else {
            vblank - Duration::from_micros((-offset) as u64)
        };
        let stamp = vblank + Duration::from_micros(5300);
        let captured = filter.adjust(now, now, Some(stamp));
        assert!(captured <= now, "frame {frame} timestamp exceeded now");
        adjusted.push(captured);
    }
    for pair in adjusted[35..].windows(2) {
        let delta = pair[1].duration_since(pair[0]);
        assert!(
            delta >= Duration::from_micros(8000) && delta <= Duration::from_micros(8600),
            "settled WGC interval drifted: {delta:?}"
        );
    }
    // Past stamps paired with the QPC-sampled `now` remain untouched even when
    // an earlier loop timestamp precedes the stamp.
    let mut past_filter = wgc::FutureStampFilter::default();
    let stale_now = base;
    let sampled_now = stale_now + Duration::from_millis(2);
    let (past_captured, past_stamp) =
        qpc_timestamps_at(100_000_000 - 5_000, 100_000_000, 10_000_000, sampled_now);
    assert!(past_stamp.unwrap() > stale_now);
    assert_eq!(
        past_filter.adjust(sampled_now, past_captured, past_stamp),
        past_captured
    );
    assert_eq!(past_captured, sampled_now - Duration::from_micros(500));

    // After a pause past MAX_GAP, a previously active filter resets to pass-through.
    let resumed_now = *adjusted.last().unwrap() + Duration::from_millis(200);
    let resumed_stamp = resumed_now - Duration::from_millis(2);
    assert_eq!(
        filter.adjust(resumed_now, resumed_stamp, Some(resumed_stamp)),
        resumed_stamp
    );
}

#[test]
fn future_wgc_stamps_oscillating_across_now_stay_smooth_and_decay_cleanly() {
    let base = Instant::now() + Duration::from_secs(10);
    let mut filter = wgc::FutureStampFilter::default();
    let period = Duration::from_nanos(8_333_333);
    // Callback arrival jitters around scanout so `stamp - now` oscillates from -0.5 ms to +1.5 ms.
    let offsets_us: [i64; 6] = [1000, -1000, 1000, -500, 900, -1000];
    let mut adjusted = Vec::new();
    for frame in 0..100u32 {
        let vblank = base + period * frame;
        let offset = offsets_us[frame as usize % offsets_us.len()];
        let now = if offset >= 0 {
            vblank + Duration::from_micros(offset as u64)
        } else {
            vblank - Duration::from_micros((-offset) as u64)
        };
        let stamp = vblank + Duration::from_micros(500);
        let raw_captured = stamp.min(now);
        let captured = filter.adjust(now, raw_captured, Some(stamp));
        assert!(captured <= now, "frame {frame} timestamp exceeded now");
        if let Some(&prev) = adjusted.last() {
            assert!(
                captured > prev,
                "frame {frame} timestamp was not monotonic: {captured:?} <= {prev:?}"
            );
        }
        adjusted.push(captured);
    }
    // Once engaged on the first future sample (frame 1), contiguous `stamp <= now`
    // frames keep the same bias instead of jumping by +bias and breaking cadence.
    for (idx, pair) in adjusted[1..].windows(2).enumerate() {
        let delta = pair[1].duration_since(pair[0]);
        assert!(
            delta >= Duration::from_micros(8000) && delta <= Duration::from_micros(8600),
            "oscillating interval {idx} drifted: {delta:?}"
        );
    }
    // Sustained past stamps let the sliding window decay bias smoothly back to 0.
    let mut prev = *adjusted.last().unwrap();
    for frame in 100..180u32 {
        let vblank = base + period * frame;
        let now = vblank + Duration::from_millis(2);
        let stamp = vblank + Duration::from_micros(500);
        let captured = filter.adjust(now, stamp, Some(stamp));
        assert!(captured <= now, "decay frame {frame} exceeded now");
        assert!(captured > prev, "decay frame {frame} was not monotonic");
        if frame >= 170 {
            assert_eq!(captured, stamp, "bias did not decay to pass-through");
        }
        prev = captured;
    }
    // An implausible future spike (> MAX_LEAD) falls back to `captured` without poisoning bias.
    let engage_now = base + period * 180;
    assert_eq!(
        filter.adjust(
            engage_now,
            engage_now,
            Some(engage_now + Duration::from_micros(1500))
        ),
        engage_now
    );
    let spike_now = base + period * 181;
    let spike_stamp = spike_now + Duration::from_millis(200);
    assert_eq!(
        filter.adjust(spike_now, spike_now, Some(spike_stamp)),
        spike_now
    );
    let recover_now = base + period * 182;
    let recover_stamp = recover_now + Duration::from_micros(1500);
    assert_eq!(
        filter.adjust(recover_now, recover_now, Some(recover_stamp)),
        recover_now
    );
    let follow_now = base + period * 183;
    let follow_stamp = follow_now + Duration::from_micros(1000);
    assert_eq!(
        filter.adjust(follow_now, follow_now, Some(follow_stamp)),
        follow_now - Duration::from_micros(500)
    );
}

#[test]
fn working_wgc_and_explicit_ddx_do_not_open_another_backend() {
    let w = RecordedWarnings::default();
    for kind in ["wgc", "ddx", "dxgi", "dda"] {
        let mut attempts = 0;
        open_stream_capture(kind, &w, |backend| {
            attempts += 1;
            assert_eq!(backend, kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }
    for kind in ["ddx", "dxgi", "dda"] {
        let mut attempts = 0;
        let error = open_stream_capture::<()>(kind, &w, |_| {
            attempts += 1;
            bail!("duplication lost access")
        })
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert_eq!(error.to_string(), "duplication lost access");
    }
}

#[test]
fn jittery_future_dwm_leads_stay_monotonic_and_avoid_multi_ms_backward_bias() {
    let base = Instant::now() + Duration::from_secs(10);
    let period = Duration::from_nanos(8_333_333);
    let mut filter = wgc::FutureStampFilter::default();
    let leads_us: [u64; 10] = [200, 7900, 500, 6800, 1200, 8000, 0, 5400, 300, 7400];
    let mut prev = None;
    for frame in 0..120u32 {
        let now = base + period * frame;
        let lead = Duration::from_micros(leads_us[frame as usize % leads_us.len()]);
        let stamp = now + lead;
        let adjusted = filter.adjust(now, now, Some(stamp));
        assert!(adjusted <= now, "frame {frame} exceeded now");
        assert!(
            now.duration_since(adjusted) <= Duration::from_micros(1500),
            "frame {frame} backdated by {:?}",
            now.duration_since(adjusted)
        );
        if let Some(prev) = prev {
            assert!(
                adjusted > prev,
                "frame {frame} not monotonic: {adjusted:?} <= {prev:?}"
            );
        }
        prev = Some(adjusted);
    }

    // 780M-style mixed future (+0..+7 ms) and past (-2.5 ms) stamps must not
    // subtract a stale bucket_max from past frames.
    let mut mixed = wgc::FutureStampFilter::default();
    let mut prev = None;
    let mixed_offsets_us: [i64; 8] = [6500, -1800, 7200, 400, -2500, 5900, 100, 7800];
    for frame in 0..96u32 {
        let now = base + period * frame;
        let offset = mixed_offsets_us[frame as usize % mixed_offsets_us.len()];
        let (raw_captured, stamp) = if offset >= 0 {
            (now, now + Duration::from_micros(offset as u64))
        } else {
            let s = now - Duration::from_micros((-offset) as u64);
            (s, s)
        };
        let adjusted = mixed.adjust(now, raw_captured, Some(stamp));
        assert!(adjusted <= now, "mixed frame {frame} exceeded now");
        if offset >= 0 {
            assert!(
                now.duration_since(adjusted) <= Duration::from_micros(1500),
                "mixed future frame {frame} backdated by {:?}",
                now.duration_since(adjusted)
            );
        } else {
            assert!(
                now.duration_since(adjusted) <= Duration::from_micros((-offset) as u64 + 500),
                "mixed past frame {frame} over-backdated by {:?}",
                now.duration_since(adjusted)
            );
        }
        if let Some(prev) = prev {
            assert!(
                adjusted > prev,
                "mixed frame {frame} not monotonic: {adjusted:?} <= {prev:?}"
            );
        }
        prev = Some(adjusted);
    }
}

#[test]
fn isolated_late_callback_on_steady_future_dwm_leads_preserves_bias() {
    let base = Instant::now() + Duration::from_secs(10);
    // 60 fps stream on a 120 Hz monitor (16.667 ms steps on an 8.333 ms vblank grid)
    // with steady +5.8 ms future DWM stamps and an isolated 5 ms late callback.
    let period = Duration::from_nanos(16_666_667);
    let steady_lead = Duration::from_micros(5800);
    let mut filter = wgc::FutureStampFilter::default();
    let mut adjusted = Vec::new();
    for frame in 0..80u32 {
        let vblank = base + period * frame;
        let now = if frame == 40 {
            vblank + Duration::from_millis(5)
        } else {
            vblank
        };
        let stamp = vblank + steady_lead;
        let captured = filter.adjust(now, now, Some(stamp));
        assert!(captured <= now, "frame {frame} exceeded now");
        // Bias must remain at +5.8 ms (keeping captured at vblank), rather than
        // dropping to min_lead (+0.8 ms) and clamping frame 40 or 41..79 to `now`.
        assert_eq!(
            captured, vblank,
            "frame {frame} drifted/clamped away from vblank (bias flipped to min_lead)"
        );
        adjusted.push(captured);
    }
    for (idx, pair) in adjusted.windows(2).enumerate() {
        let delta = pair[1].duration_since(pair[0]);
        assert_eq!(
            delta, period,
            "interval {idx} broke 60 fps cadence after isolated callback jitter: {delta:?}"
        );
    }
}

mod gpu_selection_tests;
mod native_tests;
