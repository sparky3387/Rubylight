//! Shared fixture verification and timing helpers for Windows and Unix PyroWave SDK GPU tests.

use std::collections::HashSet;

use rubylight_protocol::pyrowave::Records;

use super::super::*;

pub(super) fn verify_fixtures(mut decode: impl FnMut(&Fixture, GpuConfig) -> [Vec<u16>; 3]) {
    let mut failed = Vec::new();
    for (n, fixture) in fixtures().iter().enumerate() {
        let config = fixture.config();
        let planes = decode(fixture, config);

        let mut offset = 0;
        let (mut golden, mut rounded) = (0.0f32, 0.0f32);
        for (p, samples) in planes.iter().enumerate() {
            let (width, height) = config.plane_size(p);
            assert_eq!(samples.len(), (width * height) as usize);
            for raw in samples {
                let expected = if fixture.ten {
                    let v = u16::from_le_bytes([fixture.yuv[offset], fixture.yuv[offset + 1]]);
                    offset += 2;
                    v
                } else {
                    let v = u16::from(fixture.yuv[offset]);
                    offset += 1;
                    v
                };
                golden = golden.max((code(*raw, fixture.ten) - f32::from(expected)).abs());
                rounded =
                    rounded.max((code(*raw, fixture.ten).round() - f32::from(expected)).abs());
            }
        }
        assert_eq!(offset, fixture.yuv.len());

        let mut cpu = Cpu::new(
            fixture.width as usize,
            fixture.height as usize,
            fixture.full,
        )
        .unwrap();
        cpu.decode(fixture.bin).unwrap();
        let against_cpu = max_error_vs_cpu(&planes, &cpu, config);
        println!(
            "fixture {n} ({}x{} 444={} 10-bit={}): max error {golden:.3} code values against the .yuv ({rounded} once rounded to a code), {against_cpu:.3} against the CPU decoder",
            fixture.width, fixture.height, fixture.full, fixture.ten
        );
        // A picture is shown as whole codes, so the reference is matched within 1 code once
        // rounded; unrounded, the 10-bit planes stray a little past 1 from the reference, which was
        // made with FP32 storage. The CPU decoder's own test allows 1.1 for the same fixtures.
        if rounded > 1.0 || against_cpu >= 1.1 {
            failed.push(format!("fixture {n}: {rounded} codes from the reference once rounded, {against_cpu} from the CPU decoder"));
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

pub(super) fn verify_lossy_whole_and_early(
    gpu: &mut GpuDecoder,
    config: GpuConfig,
    mut decode_planes: impl FnMut(&mut GpuDecoder) -> [Vec<u16>; 3],
) {
    let fixtures = fixtures();
    let (older, newer) = (&fixtures[0], &fixtures[1]);
    let first = host_packets(&bitstream(older.bin));
    let second = host_packets(&bitstream(newer.bin));
    let count = second.len();
    for lost in [
        vec![],
        vec![1],
        vec![1, count - 2],
        vec![count - 1],
        (1..count - 1).step_by(2).collect(),
    ] {
        let frames = [arrived(&first, &[]), arrived(&second, &lost)];
        let mut cpu = Cpu::new(132, 98, false).unwrap();
        let mut whole = Records::with_geometry(132, 98, false);
        let mut early = Records::with_geometry(132, 98, false);
        for (n, packets) in frames.iter().enumerate() {
            let data = envelope(packets);
            cpu.decode(&data).unwrap();

            gpu.clear();
            assert!(whole.push_frame(&data, |packet| gpu.push_packet(packet).is_ok()));
            assert!(gpu.is_ready(false));
            let whole_planes = decode_planes(gpu);
            let whole_error = max_error_vs_cpu(&whole_planes, &cpu, config);

            gpu.clear();
            let mut pushed = HashSet::new();
            early.begin_frame();
            for (flags, payload) in packets {
                assert!(early.feed_packet(*flags, payload));
                early.drain_new(|index, record| {
                    gpu.push_packet(record).unwrap();
                    assert!(pushed.insert(index), "record {index} twice");
                });
            }
            let early_pushed = pushed.len();
            assert!(early.finish_frame(|packet| {
                if word(packet, 0) & HEADER_BIT != 0 || !pushed.contains(&(word(packet, 4) >> 8)) {
                    gpu.push_packet(packet).unwrap();
                }
                true
            }));
            assert!(gpu.is_ready(false));
            let early_planes = decode_planes(gpu);
            let early_error = max_error_vs_cpu(&early_planes, &cpu, config);
            assert!(
                early_planes == whole_planes,
                "lost {lost:?}, frame {n}: the early planes differ from the whole planes"
            );
            println!(
                "lost {lost:?}, frame {n}: {early_pushed} records pushed early; max error {whole_error:.3} whole, {early_error:.3} early (code values from the CPU decoder)"
            );
            assert!(
                whole_error < 1.1 && early_error < 1.1,
                "lost {lost:?}, frame {n}: {whole_error} whole, {early_error} early"
            );
        }
    }
}

pub(super) fn ring_fixtures(slots: usize) -> (GpuConfig, [Vec<Vec<u8>>; 2], Vec<Cpu>) {
    let fixtures = fixtures();
    // Both are 132x98 4:2:0, decoded to 8-bit planes.
    let config = GpuConfig {
        ten_bit: false,
        slots,
        ..fixtures[0].config()
    };
    let packets = [fixtures[0].packets(), fixtures[1].packets()];
    let cpu = fixtures[..2]
        .iter()
        .map(|f| {
            let mut cpu = Cpu::new(132, 98, false).unwrap();
            cpu.decode(f.bin).unwrap();
            cpu
        })
        .collect();
    (config, packets, cpu)
}

pub(super) fn check_ring_frame(
    k: usize,
    slot: usize,
    planes: &[Vec<u16>; 3],
    cpu: &[Cpu],
    config: GpuConfig,
) -> f32 {
    let own = max_error_vs_cpu(planes, &cpu[k % 2], config);
    let other = max_error_vs_cpu(planes, &cpu[1 - k % 2], config);
    assert!(
        own < 1.1,
        "frame {k} (picture {}, plane set {}) is {own} code values from its own fixture",
        k % 2,
        slot
    );
    assert!(
        other > 2.0,
        "frame {k}: the two fixtures are not told apart by this test ({other})"
    );
    own
}

pub(super) fn format_gpu_time(gpu_ms: &mut [f64]) -> String {
    if gpu_ms.is_empty() {
        "no GPU time parsed".to_owned()
    } else {
        let p50 = percentile(gpu_ms, 50);
        let p95 = percentile(gpu_ms, 95);
        format!(
            "GPU p50 {p50:.3} ms p95 {p95:.3} ms ({} samples)",
            gpu_ms.len()
        )
    }
}
