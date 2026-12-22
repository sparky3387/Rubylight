//! The HDR statistics pass: readback parsing, and on a GPU the histogram,
//! extremes and percentiles of synthetic frames against the same samples
//! taken on the CPU.
use super::*;
use crate::capture::{ComGuard, Device, GpuImage, Image, Pixel};
use butterpollo_media_policy::hdr_dynamic::{FrameStats, nits_to_pq};

/// Words for `samples` in `bins` (bin, count), with `min` and `max`.
fn words(min: f32, max: f32, bins: &[(usize, u32)]) -> Vec<u32> {
    let mut words = vec![0; WORDS];
    words[0] = min.to_bits();
    words[1] = max.to_bits();
    for &(bin, count) in bins {
        words[2 + bin] += count;
    }
    words
}

#[test]
fn readout_parses_consistent_words() {
    let readout = HdrStatsReadout::parse(7, 4, &words(0.25, 0.75, &[(256, 3), (768, 1)])).unwrap();
    assert_eq!(readout.conversion, 7);
    assert_eq!((readout.min_pq, readout.max_pq), (0.25, 0.75));
    assert_eq!(readout.histogram.len(), HDR_STATS_BINS);
    assert_eq!(readout.histogram[256], 3);
    let stats = readout.frame_stats().unwrap();
    assert_eq!(
        Some(stats),
        FrameStats::from_histogram(&readout.histogram, 0.25, 0.75)
    );
    // P50 reaches into bin 256 and P99 into bin 768, clamped to the extremes.
    assert_eq!(stats.percentiles_pq[4], 257. / 1024.);
    assert_eq!(stats.percentiles_pq[8], 0.75);
    // One PQ value fills one bin; the top bin holds 1.0.
    assert!(HdrStatsReadout::parse(1, 2, &words(0.5, 0.5, &[(512, 2)])).is_ok());
    assert!(HdrStatsReadout::parse(1, 1, &words(1., 1., &[(1023, 1)])).is_ok());
    assert!(HdrStatsReadout::parse(1, 1, &words(0., 0., &[(0, 1)])).is_ok());

    // Zero-allocation HdrStatsSample::parse matches HdrStatsReadout::parse().frame_stats().
    let sample = HdrStatsSample::parse(7, 4, &words(0.25, 0.75, &[(256, 3), (768, 1)])).unwrap();
    assert_eq!(sample.conversion, 7);
    assert_eq!((sample.min_pq, sample.max_pq), (0.25, 0.75));
    assert_eq!(sample.stats, Some(stats));
}

#[test]
fn cursor_only_static_desktop_skips_redundant_hdr_stats_only_when_unchanged() {
    let mut base = [0u32; 20];
    base[0] = 3840;
    base[1] = 2160;
    base[5] = 1; // hdr
    base[9] = 200f32.to_bits(); // sdrWhiteScale
    base[10] = 1.0f32.to_bits(); // hdrScale
    base[19] = 1000;

    // First frame (no previous desktop key) always measures.
    assert!(!should_skip_cursor_only_stats(None, false, 42, base));
    let key = desktop_stats_key(42, base);
    assert!(key.is_some());

    // Same desktop origin + cursor-only update + cursor words moved -> skips pass.
    let mut moved_cursor = base;
    moved_cursor[12] = 500;
    moved_cursor[13] = 300;
    moved_cursor[14] = 32;
    moved_cursor[15] = 32;
    moved_cursor[16] = 1;
    assert!(should_skip_cursor_only_stats(key, false, 42, moved_cursor));

    // Fresh desktop update -> never skips.
    assert!(!should_skip_cursor_only_stats(key, true, 42, moved_cursor));
    // Origin 0 (synthetic/untracked frame) -> never skips.
    assert!(!should_skip_cursor_only_stats(key, false, 0, moved_cursor));
    // New desktop origin -> never skips.
    assert!(!should_skip_cursor_only_stats(key, false, 43, moved_cursor));
    // SDR white or tone-map constant changed -> never skips.
    let mut brighter = moved_cursor;
    brighter[9] = 300f32.to_bits();
    assert!(!should_skip_cursor_only_stats(key, false, 42, brighter));
    let mut new_peak = moved_cursor;
    new_peak[19] = 400;
    assert!(!should_skip_cursor_only_stats(key, false, 42, new_peak));

    // A non-capture conversion (`capture == None`) must clear `last_desktop` so
    // an older origin reappearing later with `!desktop_updated` never skips.
    let mut tracked = None;
    assert!(!update_desktop_stats_key(
        &mut tracked,
        Some((true, 42)),
        base
    ));
    assert!(update_desktop_stats_key(
        &mut tracked,
        Some((false, 42)),
        moved_cursor
    ));
    assert!(!update_desktop_stats_key(&mut tracked, None, base));
    assert_eq!(tracked, None);
    assert!(!update_desktop_stats_key(
        &mut tracked,
        Some((false, 42)),
        moved_cursor
    ));
}

#[test]
fn readout_rejects_inconsistent_words() {
    let good = words(0.25, 0.75, &[(256, 3), (768, 1)]);
    let parse = |samples, words: &[u32]| HdrStatsReadout::parse(1, samples, words);
    assert!(parse(4, &good).is_ok());
    // Wrong length, lost or extra samples, an empty histogram.
    assert!(parse(4, &good[..WORDS - 1]).is_err());
    assert!(parse(5, &good).is_err());
    assert!(parse(3, &good).is_err());
    assert!(parse(0, &words(0.25, 0.75, &[])).is_err());
    // The shader's untouched clear: no sample reached the extremes.
    let mut cleared = good.clone();
    cleared[0] = u32::MAX;
    cleared[1] = 0;
    assert!(parse(4, &cleared).is_err());
    // Extremes out of order, out of range or not a number.
    assert!(parse(4, &words(0.75, 0.25, &[(256, 3), (768, 1)])).is_err());
    assert!(parse(4, &words(0.25, 1.5, &[(256, 3), (768, 1)])).is_err());
    assert!(parse(4, &words(-0.25, 0.75, &[(256, 3), (768, 1)])).is_err());
    assert!(parse(4, &words(f32::NAN, 0.75, &[(256, 3), (768, 1)])).is_err());
    // Extremes outside the occupied bins, as a torn copy would leave them.
    assert!(parse(4, &words(0.2, 0.75, &[(256, 3), (768, 1)])).is_err());
    assert!(parse(4, &words(0.25, 0.8, &[(256, 3), (768, 1)])).is_err());
}

#[test]
fn a_pass_that_failed_to_run_leaves_its_slot_no_fence_to_wait_for() {
    // `submit_hdr_stats` marks the pass in flight before `execute`.
    let mut stats = u64::MAX;
    let error = executed(&mut stats, Err(anyhow::anyhow!("execute failed")), false).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "execute failed",
        "the pass's error is returned"
    );
    assert_eq!(
        stats, 0,
        "the slot's next conversion would wait for a value nothing signals"
    );
    // When `execute` retired the queue (`Signal` failed after `ExecuteCommandLists`),
    // `stats` must stay `u64::MAX` so cleanup retains the live capture and stats buffers.
    let mut stats = u64::MAX;
    let error = executed(&mut stats, Err(anyhow::anyhow!("signal failed")), true).unwrap_err();
    assert_eq!(format!("{error:#}"), "signal failed");
    assert_eq!(stats, u64::MAX);
    let mut stats = u64::MAX;
    assert_eq!(executed(&mut stats, Ok(42), false).unwrap(), 42);
    assert_eq!(stats, 42);
}

#[test]
fn grid_strides_large_sources_and_samples_small_ones_whole() {
    assert_eq!(grid(1920, 1080), (240, 135));
    assert_eq!(grid(3840, 2160), (240, 135));
    assert_eq!(grid(7680, 4320), (240, 135));
    assert_eq!(grid(96, 48), (96, 48));
    assert_eq!(grid(0, 0), (1, 1));
}

struct Rig {
    _com: ComGuard,
    gpu: Device,
    compute: Arc<Compute>,
}
impl Rig {
    fn new() -> Result<Self> {
        let _com = ComGuard::new()?;
        let gpu = Device::new("")?;
        let compute = Compute::for_device(&gpu.device)?;
        Ok(Self { _com, gpu, compute })
    }
    /// A converter for `image`, an HDR stream unless it is BGRA, with the
    /// statistics on.
    fn converter(&self, image: &Image) -> Result<Converter> {
        let hdr = image.pixel != Pixel::Bgra8;
        let mut converter = Converter::new(self.compute.clone(), image.width, image.height, hdr)?;
        converter.values = crate::gpu_color::constants(
            &butterpollo_media_policy::rtsp::Negotiated {
                width: image.width,
                height: image.height,
                codec: 1,
                hdr,
                ..Default::default()
            },
            (image.width, image.height, image.pixel),
            [100., 1.],
            None,
        );
        converter.enable_hdr_stats()?;
        Ok(converter)
    }
    /// Convert `image` as a pooled capture, leaving its statistics queued.
    /// Returns the conversion, its slot and the capture's readers.
    fn queue(
        &self,
        converter: &mut Converter,
        image: &Image,
    ) -> Result<(Converted, usize, Arc<AtomicU64>)> {
        let mut source = GpuImage::upload_settled(&self.gpu, image)?;
        let readers = Arc::new(AtomicU64::new(0));
        source.ready = Some(Ready {
            fence: self.compute.fence.clone(),
            value: 0,
            device: self.compute.device.as_raw() as usize,
            readers: Some(readers.clone()),
            reader_fence: Some(self.compute.fence.clone()),
            compute_read: None,
        });
        let opened = self.compute.open(&source.texture)?;
        let converted = converter.convert(&opened, format(image.pixel), None, &source)?;
        let slot = (0..SLOTS)
            .find(|&slot| converter.slots[slot].fence == converted.conversion)
            .context("the conversion's slot")?;
        assert_eq!(readers.load(Ordering::Acquire), converted.conversion);
        Ok((converted, slot, readers))
    }
    /// [`Rig::queue`], submit the statistics, then wait for everything on the
    /// queue. The capture's readers must cover the pass, which still reads
    /// the source after the conversion.
    fn convert(&self, converter: &mut Converter, image: &Image) -> Result<Converted> {
        let (converted, slot, readers) = self.queue(converter, image)?;
        converter.submit_hdr_stats()?;
        assert_ne!(converter.slots[slot].stats, QUEUED);
        assert_eq!(
            readers.load(Ordering::Acquire),
            converter.slots[slot].last(),
            "the capture was handed back before every read of its source"
        );
        converted.wait()?;
        self.compute.wait(self.compute.signal()?)?;
        Ok(converted)
    }
}
/// Grey scRGB FP16 at `nits(x, y)`.
fn scrgb(width: u32, height: u32, nits: impl Fn(u32, u32) -> f32) -> Image {
    let mut bytes = Vec::with_capacity((width * height * 8) as usize);
    for y in 0..height {
        for x in 0..width {
            let grey = half::f16::from_f32(nits(x, y) / 80.)
                .to_bits()
                .to_le_bytes();
            for _ in 0..3 {
                bytes.extend_from_slice(&grey);
            }
            bytes.extend_from_slice(&half::f16::ONE.to_bits().to_le_bytes());
        }
    }
    Image {
        width,
        height,
        stride: width as usize * 8,
        bytes,
        captured: std::time::Instant::now(),
        pixel: Pixel::RgbaF16,
    }
}
/// Grey PQ R10G10B10A2 at `code(x, y)`.
fn pq10(width: u32, height: u32, code: impl Fn(u32, u32) -> u32) -> Image {
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let code = code(x, y).min(1023);
            bytes.extend_from_slice(&(code | code << 10 | code << 20 | 3 << 30).to_le_bytes());
        }
    }
    Image {
        width,
        height,
        stride: width as usize * 4,
        bytes,
        captured: std::time::Instant::now(),
        pixel: Pixel::Rgba10Pq,
    }
}
/// The PQ value each pixel of `image` holds, as written.
fn pixel_pq(image: &Image, x: u32, y: u32) -> f32 {
    let at = y as usize * image.stride;
    match image.pixel {
        Pixel::RgbaF16 => {
            let at = at + x as usize * 8;
            let grey = half::f16::from_le_bytes([image.bytes[at], image.bytes[at + 1]]);
            nits_to_pq(grey.to_f32() * 80.)
        }
        Pixel::Rgba10Pq => {
            let at = at + x as usize * 4;
            let word = u32::from_le_bytes(image.bytes[at..at + 4].try_into().unwrap());
            (word & 1023) as f32 / 1023.
        }
        Pixel::Bgra8 => unreachable!("an SDR source"),
    }
}
/// The CPU's own samples at the pass's cell centres: the histogram and extremes.
fn sampled(image: &Image) -> (Vec<u32>, f32, f32) {
    let (columns, rows) = grid(image.width, image.height);
    let mut histogram = vec![0; HDR_STATS_BINS];
    let (mut min, mut max) = (f32::MAX, 0f32);
    for row in 0..rows {
        for column in 0..columns {
            let x = (2 * column + 1) * image.width / (2 * columns);
            let y = (2 * row + 1) * image.height / (2 * rows);
            let pq = pixel_pq(image, x, y);
            histogram[((pq * 1024.) as usize).min(1023)] += 1;
            min = min.min(pq);
            max = max.max(pq);
        }
    }
    (histogram, min, max)
}
fn close(actual: f32, expected: f32, tolerance: f32, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: {actual} is not within {tolerance} of {expected}"
    );
}
/// Convert `image` and check its statistics against [`sampled`]; returns them.
fn check(rig: &Rig, image: &Image, what: &str) -> Result<FrameStats> {
    let mut converter = rig.converter(image)?;
    let converted = rig.convert(&mut converter, image)?;
    let readout = converter
        .latest_hdr_stats(0)?
        .with_context(|| format!("{what}: no statistics"))?;
    assert_eq!(readout.conversion, converted.conversion, "{what}");
    compare(&readout, image, what)
}
/// `readout` against the CPU's samples of `image` ([`sampled`]).
fn compare(readout: &HdrStatsReadout, image: &Image, what: &str) -> Result<FrameStats> {
    let (histogram, min, max) = sampled(image);
    let (columns, rows) = grid(image.width, image.height);
    let mass: u64 = readout
        .histogram
        .iter()
        .map(|&count| u64::from(count))
        .sum();
    assert_eq!(mass, u64::from(columns * rows), "{what}: histogram mass");
    close(readout.min_pq, min, 2e-3, &format!("{what} min"));
    close(readout.max_pq, max, 2e-3, &format!("{what} max"));
    let gpu = readout.frame_stats().context("GPU frame statistics")?;
    let cpu = FrameStats::from_histogram(&histogram, min, max).context("CPU frame statistics")?;
    for (slot, percentage) in [(4, "P50"), (8, "P99")] {
        close(
            gpu.percentiles_pq[slot],
            cpu.percentiles_pq[slot],
            2.5 / 1024.,
            &format!("{what} {percentage}"),
        );
    }
    close(gpu.mean_pq, cpu.mean_pq, 2e-3, &format!("{what} mean"));
    Ok(gpu)
}

/// Flat frames, each with the nits it holds.
fn flat_frames(width: u32, height: u32) -> [(&'static str, Image, f32); 3] {
    [
        ("scRGB 100 nits", scrgb(width, height, |_, _| 100.), 100.),
        ("scRGB 1000 nits", scrgb(width, height, |_, _| 1000.), 1000.),
        (
            "PQ 1000 nits",
            pq10(width, height, |_, _| {
                (nits_to_pq(1000.) * 1023.).round() as u32
            }),
            1000.,
        ),
    ]
}
/// The statistics of a flat frame holding `nits`.
fn check_flat(stats: &FrameStats, image: &Image, nits: f32, what: &str) {
    let pq = pixel_pq(image, 0, 0);
    close(pq, nits_to_pq(nits), 1e-3, what);
    close(stats.min_pq, pq, 2e-3, what);
    close(stats.max_pq, pq, 2e-3, what);
    close(stats.percentiles_pq[4], pq, 2e-3, what);
    close(stats.percentiles_pq[8], pq, 2e-3, what);
}
/// Black on the left half, a ramp to 4000 nits on the right, linear in
/// light (scRGB) or in PQ, each with its P99, 98% up the ramp.
fn split_frames(width: u32, height: u32) -> [(&'static str, Image, f32); 2] {
    let half = width / 2;
    let peak = nits_to_pq(4000.);
    [
        (
            "scRGB split",
            scrgb(width, height, |x, _| {
                if x < half {
                    0.
                } else {
                    4000. * (x - half + 1) as f32 / half as f32
                }
            }),
            nits_to_pq(0.98 * 4000.),
        ),
        (
            "PQ split",
            pq10(width, height, |x, _| {
                if x < half {
                    0
                } else {
                    (1023. * peak * (x - half + 1) as f32 / half as f32).round() as u32
                }
            }),
            0.98 * peak,
        ),
    ]
}
/// The statistics of a split frame with its `p99`.
fn check_split(stats: &FrameStats, p99: f32, what: &str) {
    close(stats.min_pq, 0., 1e-6, what);
    // The last cell centre is a few pixels short of the ramp's end.
    close(stats.max_pq, nits_to_pq(4000.), 4e-3, what);
    // Half the samples are black: P50 is the first bin's upper edge.
    close(stats.percentiles_pq[4], 1. / 1024., 1e-6, what);
    close(stats.percentiles_pq[8], p99, 4e-3, what);
}

#[test]
#[ignore = "requires D3D12 compute"]
fn hdr_stats_measure_flat_and_split_frames() -> Result<()> {
    let rig = Rig::new()?;
    let (width, height) = (1920, 1080);
    for (what, image, nits) in &flat_frames(width, height) {
        check_flat(&check(&rig, image, what)?, image, *nits, what);
    }
    for (what, image, p99) in &split_frames(width, height) {
        check_split(&check(&rig, image, what)?, *p99, what);
    }
    Ok(())
}

#[test]
#[ignore = "requires D3D12 compute"]
fn hlg_stream_statistics_end_at_the_1000_nit_grading() -> Result<()> {
    let rig = Rig::new()?;
    // Half the frame at 100 nits, half at 4000: an HLG stream's signal ends
    // at 1000 nits, and so do its statistics.
    for image in [
        scrgb(64, 32, |x, _| if x < 32 { 100. } else { 4000. }),
        pq10(64, 32, |x, _| {
            (nits_to_pq(if x < 32 { 100. } else { 4000. }) * 1023.).round() as u32
        }),
    ] {
        let mut converter = rig.converter(&image)?;
        // cbuffer Config: hdr=5, 2 for HLG (`gpu_color::constants`).
        converter.values[5] = 2;
        let converted = rig.convert(&mut converter, &image)?;
        let readout = converter.latest_hdr_stats(0)?.context("HLG statistics")?;
        assert_eq!(readout.conversion, converted.conversion);
        let what = format!("HLG {:?}", image.pixel);
        close(
            readout.max_pq,
            nits_to_pq(1000.),
            2e-3,
            &format!("{what} max"),
        );
        close(
            readout.min_pq,
            pixel_pq(&image, 0, 0),
            2e-3,
            &format!("{what} min"),
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires D3D12 compute"]
fn hdr_stats_follow_hdr_conversions_only() -> Result<()> {
    let rig = Rig::new()?;
    let sdr = Image {
        width: 64,
        height: 32,
        stride: 64 * 4,
        bytes: vec![200; 64 * 32 * 4],
        captured: std::time::Instant::now(),
        pixel: Pixel::Bgra8,
    };
    let mut converter = rig.converter(&sdr)?;
    rig.convert(&mut converter, &sdr)?;
    assert!(converter.latest_hdr_stats(0)?.is_none());
    let hdr = scrgb(64, 32, |x, _| 10. * x as f32);
    let mut converter = rig.converter(&hdr)?;
    let mut newest = 0;
    for _ in 0..SLOTS + 2 {
        let converted = rig.convert(&mut converter, &hdr)?;
        // Each pass runs behind the encoder's signal, in its own submission.
        let slot = (0..SLOTS)
            .find(|&slot| converter.slots[slot].fence == converted.conversion)
            .context("the conversion's slot")?;
        assert!(converter.slots[slot].stats > converted.conversion);
        let readout = converter
            .latest_hdr_stats(newest)?
            .context("statistics for the conversion")?;
        assert_eq!(readout.conversion, converted.conversion);
        assert!(converter.latest_hdr_stats(converted.conversion)?.is_none());
        newest = converted.conversion;
    }
    // Back to SDR: the slot it converts in loses its statistics.
    converter.values[5] = 0;
    converter.values[4] = 1;
    let converted = rig.convert(&mut converter, &hdr)?;
    let slot = (0..SLOTS)
        .find(|&slot| converter.slots[slot].fence == converted.conversion)
        .context("the conversion's slot")?;
    assert_eq!(converter.slots[slot].stats, 0);
    let stats = converter.hdr_stats.as_deref().context("statistics on")?;
    assert_eq!(stats.slots[slot].queued, None);
    assert_eq!(stats.slots[slot].measured, None);
    assert!(
        converter
            .latest_hdr_stats(converted.conversion - 1)?
            .is_none()
    );
    Ok(())
}

#[test]
#[ignore = "requires D3D12 compute"]
fn hdr_stats_skip_captures_read_on_another_timeline() -> Result<()> {
    let rig = Rig::new()?;
    let hdr = scrgb(64, 32, |_, _| 5.);
    let mut converter = rig.converter(&hdr)?;
    let mut source = GpuImage::upload_settled(&rig.gpu, &hdr)?;
    // SAFETY: A new fence on the queue's live device.
    let other: ID3D12Fence = unsafe { rig.compute.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    source.ready = Some(Ready {
        fence: rig.compute.fence.clone(),
        value: 0,
        device: rig.compute.device.as_raw() as usize,
        readers: Some(Arc::new(AtomicU64::new(0))),
        reader_fence: Some(other),
        compute_read: None,
    });
    let opened = rig.compute.open(&source.texture)?;
    let converted = converter.convert(&opened, format(hdr.pixel), None, &source)?;
    // Its pass would make `submit_hdr_stats` wait for the GPU on the CPU.
    let slot = (0..SLOTS)
        .find(|&slot| converter.slots[slot].fence == converted.conversion)
        .context("the conversion's slot")?;
    assert_eq!(converter.slots[slot].stats, 0);
    converter.submit_hdr_stats()?;
    assert_eq!(converter.slots[slot].stats, 0);
    Ok(())
}

/// Opens a gate the queue waits behind, also when the test fails first.
struct Gate(ID3D12Fence);
impl Drop for Gate {
    fn drop(&mut self) {
        // SAFETY: A CPU-side signal of a live fence.
        let _ = unsafe { self.0.Signal(1) };
    }
}

#[test]
#[ignore = "requires D3D12 compute"]
fn hdr_stats_pass_holds_the_capture_until_it_has_run() -> Result<()> {
    let rig = Rig::new()?;
    let hdr = scrgb(64, 32, |x, _| 10. * x as f32);
    let mut converter = rig.converter(&hdr)?;
    let (converted, slot, readers) = rig.queue(&mut converter, &hdr)?;
    // `convert` submits nothing for the statistics: the encoder's frame is ready without them.
    assert_eq!(converter.slots[slot].stats, QUEUED);
    converted.wait()?;
    rig.compute.wait(rig.compute.signal()?)?;
    converter.release_completed();
    assert!(
        converter.slots[slot].capture.is_some(),
        "a queued pass lost its source"
    );
    // A pass the GPU has not run yet keeps the capture and has no readout.
    // SAFETY: A new fence on the queue's live device; the queue waits for it until `gate`
    // drops, before `converter` does.
    let gate = unsafe {
        let gate = Gate(rig.compute.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?);
        rig.compute.queue.Wait(&gate.0, 1)?;
        gate
    };
    converter.submit_hdr_stats()?;
    let pass = converter.slots[slot].stats;
    assert!(pass > converted.conversion && pass != QUEUED);
    assert_eq!(readers.load(Ordering::Acquire), pass);
    converter.release_completed();
    assert!(
        converter.slots[slot].capture.is_some(),
        "an unfinished pass lost its source"
    );
    assert!(converter.latest_hdr_stats(0)?.is_none());
    drop(gate);
    rig.compute.wait(rig.compute.signal()?)?;
    converter.release_completed();
    assert!(converter.slots[slot].capture.is_none());
    let readout = converter
        .latest_hdr_stats(0)?
        .context("statistics once the pass ran")?;
    assert_eq!(readout.conversion, converted.conversion);
    Ok(())
}

#[test]
#[ignore = "requires D3D12 compute"]
fn stopped_hdr_stats_hand_the_capture_back_and_queue_no_more() -> Result<()> {
    let rig = Rig::new()?;
    let hdr = scrgb(64, 32, |x, _| 10. * x as f32);
    let mut converter = rig.converter(&hdr)?;
    let (converted, slot, _) = rig.queue(&mut converter, &hdr)?;
    assert_eq!(converter.slots[slot].stats, QUEUED);
    // A pass failed: dynamic metadata is off for the rest of the stream.
    converter.stop_hdr_stats();
    assert_eq!(converter.slots[slot].stats, 0);
    converted.wait()?;
    rig.compute.wait(rig.compute.signal()?)?;
    converter.release_completed();
    assert!(
        converter.slots[slot].capture.is_none(),
        "a dropped pass kept the capture"
    );
    converter.submit_hdr_stats()?;
    assert!(converter.latest_hdr_stats(0)?.is_none());
    let (_, slot, _) = rig.queue(&mut converter, &hdr)?;
    assert_eq!(converter.slots[slot].stats, 0, "a stopped pass was queued");
    assert!(
        converter.enable_hdr_stats().is_err(),
        "stopped statistics came back on"
    );
    assert!(
        !rig.compute.is_stuck(),
        "the conversion's queue was retired"
    );
    Ok(())
}

/// The pass's GPU time on this machine, by timestamps around a recorded
/// pass (`cargo test ... hdr_stats_gpu_time -- --ignored --nocapture`).
#[test]
#[ignore = "requires D3D12 compute and GPU timestamp queries; prints the pass's GPU time"]
fn hdr_stats_gpu_time() -> Result<()> {
    let rig = Rig::new()?;
    let ramp = |width: u32| move |x: u32, _: u32| 4000. * x as f32 / width as f32;
    let frames = [
        ("1080p scRGB", scrgb(1920, 1080, ramp(1920))),
        ("4K scRGB", scrgb(3840, 2160, ramp(3840))),
        ("4K PQ", pq10(3840, 2160, |x, _| x * 1023 / 3840)),
    ];
    let device = &rig.compute.device;
    // SAFETY: Test-owned objects on the live device; every list is waited for before its
    // allocator is reset or its results are read, and the converter's slot 0 views and
    // constants stay unchanged while no conversion runs.
    unsafe {
        let mut queries: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: 2,
                NodeMask: 0,
            },
            &mut queries,
        )?;
        let queries = queries.context("no timestamp query heap")?;
        let ticks = focus_buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            16,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let allocator: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
        list.Close()?;
        let frequency = rig.compute.queue.GetTimestampFrequency()? as f64;
        for (what, image) in &frames {
            let mut converter = rig.converter(image)?;
            rig.convert(&mut converter, image)?;
            let stats = converter.hdr_stats.as_deref().context("statistics")?;
            let views = converter.heap.GetGPUDescriptorHandleForHeapStart();
            let config = converter.constants.GetGPUVirtualAddress();
            let mut times = Vec::new();
            for _ in 0..64 {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                stats.record(
                    &list,
                    &converter.heap,
                    views,
                    config,
                    grid(image.width, image.height),
                    &stats.slots[0].readback,
                );
                list.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                list.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ticks, 0);
                list.Close()?;
                rig.compute.wait(rig.compute.execute(&list)?)?;
                let mut mapped = std::ptr::null_mut();
                ticks.Map(0, None, Some(&mut mapped))?;
                let [start, end] = *mapped.cast::<[u64; 2]>();
                ticks.Unmap(0, None);
                times.push(end.saturating_sub(start) as f64 / frequency * 1e6);
            }
            // The pass left the conversion's statistics in slot 0's readback.
            let samples = {
                let (columns, rows) = grid(image.width, image.height);
                u64::from(columns * rows)
            };
            let words = std::slice::from_raw_parts(stats.slots[0].mapped, WORDS);
            HdrStatsReadout::parse(0, samples, words)?;
            times.sort_by(f64::total_cmp);
            println!(
                "{what} {}x{}: HDR statistics pass {:.1} us median, {:.1} us min, {:.1} us p90",
                image.width,
                image.height,
                times[times.len() / 2],
                times[0],
                times[times.len() * 9 / 10],
            );
        }
    }
    Ok(())
}

/// The D3D11 conversion of `image` on `gpu` and its statistics pass, as the
/// encoder runs them, with the newest readout once the copy has finished.
fn graphics(
    gpu: &Device,
    image: &Image,
    stats: &mut crate::gpu_color::HdrStats,
    newer_than: u64,
) -> Result<Option<HdrStatsReadout>> {
    let hdr = image.pixel != Pixel::Bgra8;
    let config = butterpollo_media_policy::rtsp::Negotiated {
        width: image.width,
        height: image.height,
        codec: 1,
        hdr,
        ..Default::default()
    };
    let mut converter =
        crate::gpu_color::Converter::new(gpu, &config, (image.width, image.height, image.pixel))?;
    let source = GpuImage::upload(gpu, image)?;
    converter.convert(&source)?;
    stats.queue(&source, &converter);
    stats.submit()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if let Some(readout) = stats.latest(newer_than)? {
            return Ok(Some(readout));
        }
        std::thread::yield_now();
    }
    Ok(None)
}

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn graphics_hdr_stats_measure_flat_and_split_frames() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let mut stats = crate::gpu_color::HdrStats::new(&gpu);
    stats.enable()?;
    let (width, height) = (1920, 1080);
    let mut newest = 0;
    let mut readout = |image: &Image, what: &str| -> Result<HdrStatsReadout> {
        let readout = graphics(&gpu, image, &mut stats, newest)?
            .with_context(|| format!("{what}: no statistics"))?;
        assert_eq!(readout.conversion, newest + 1, "{what}");
        newest = readout.conversion;
        Ok(readout)
    };
    for (what, image, nits) in &flat_frames(width, height) {
        let stats = compare(&readout(image, what)?, image, what)?;
        check_flat(&stats, image, *nits, what);
    }
    for (what, image, p99) in &split_frames(width, height) {
        check_split(&compare(&readout(image, what)?, image, what)?, *p99, what);
    }
    Ok(())
}

#[test]
#[ignore = "requires a D3D11 GPU with native P010 render views"]
fn graphics_hdr_stats_follow_hdr_conversions_until_stopped() -> Result<()> {
    let _com = ComGuard::new()?;
    let gpu = Device::new("")?;
    let hdr = scrgb(64, 32, |x, _| 10. * x as f32);
    let mut stats = crate::gpu_color::HdrStats::new(&gpu);
    // Off until enabled, and an SDR stream queues nothing.
    assert!(graphics(&gpu, &hdr, &mut stats, 0)?.is_none());
    stats.enable()?;
    let sdr = Image {
        width: 64,
        height: 32,
        stride: 64 * 4,
        bytes: vec![200; 64 * 32 * 4],
        captured: std::time::Instant::now(),
        pixel: Pixel::Bgra8,
    };
    assert!(graphics(&gpu, &sdr, &mut stats, 0)?.is_none());
    // Every staging copy goes round, and each pass is read once.
    for conversion in 1..=6 {
        let readout = graphics(&gpu, &hdr, &mut stats, conversion - 1)?
            .context("statistics for the conversion")?;
        assert_eq!(readout.conversion, conversion);
        compare(&readout, &hdr, "ramp")?;
        assert!(stats.latest(conversion)?.is_none());
    }
    stats.stop();
    assert!(graphics(&gpu, &hdr, &mut stats, 6)?.is_none());
    assert!(stats.enable().is_err(), "a stopped pass started again");
    Ok(())
}
