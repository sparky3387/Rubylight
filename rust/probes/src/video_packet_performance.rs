//! Reproducible CPU cost of frame packetization, FEC and optional encryption.
//! Pass `--slab` to measure the paced sender's pooled slabs, including smaller frames.
use anyhow::Result;
use butterpollo_crypto::crypto;
use butterpollo_media_policy::packet::{
    SlabPool, VideoPacketizer, avx512_gfni_active, gfni_active,
};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

fn packetizer(encrypted: bool) -> VideoPacketizer {
    VideoPacketizer {
        sequence: 65000,
        iv_counter: 65534,
        frame: 7,
        packet_size: 1392,
        fec_percent: 20,
        min_fec: 2,
        key: encrypted.then(|| std::array::from_fn(|i| i as u8)),
    }
}

fn slab_frame(
    wire: &mut VideoPacketizer,
    pool: &SlabPool,
    payload: &[u8],
    mut consume: impl FnMut(&[u8]),
) -> Result<()> {
    let (_, plan, mut next) = wire.conventional_blocks_slab_with_options(
        payload,
        true,
        false,
        9000,
        500,
        Default::default(),
    )?;
    for _ in &plan.layout {
        let mut slab = pool.take();
        next(&mut slab)?;
        consume(slab.as_bytes());
        pool.give(slab);
    }
    Ok(())
}

fn main() -> Result<()> {
    let slab = std::env::args_os().skip(1).any(|arg| arg == "--slab");
    let sizes: &[usize] = if slab {
        &[8, 32, 64, 96, 128, 192, 576]
    } else {
        &[32, 192, 576]
    };
    let reuse_modes: &[bool] = if slab { &[true] } else { &[false, true] };
    let mut cases = Vec::new();
    for &shards in sizes {
        let bytes = shards * 1376 - 8;
        let payload: Vec<u8> = (0..bytes)
            .map(|i| ((i * 73 + (i >> 3)) & 255) as u8)
            .collect();
        for encrypted in [false, true] {
            let packets = packetizer(encrypted).encode(&payload, true, 9000, 500)?;
            let packet_count = packets.len();
            let wire_bytes: usize = packets.iter().map(Vec::len).sum();
            let fingerprint = hex::encode(crypto::hash(&packets.concat()));
            let slab_fingerprint = {
                let mut flat = Vec::with_capacity(wire_bytes);
                slab_frame(
                    &mut packetizer(encrypted),
                    &SlabPool::default(),
                    &payload,
                    |bytes| {
                        flat.extend_from_slice(bytes);
                    },
                )?;
                hex::encode(crypto::hash(&flat))
            };
            anyhow::ensure!(
                slab_fingerprint == fingerprint,
                "conventional slab path SHA-256 {slab_fingerprint} differs from scalar {fingerprint} for data_shards={shards} encrypted={encrypted}"
            );
            for &reusable in reuse_modes {
                let mut samples = Vec::new();
                for _ in 0..7 {
                    let mut wire = packetizer(encrypted);
                    let mut buffers = Vec::new();
                    let pool = SlabPool::default();
                    let started = Instant::now();
                    let mut count = 0;
                    loop {
                        for _ in 0..8 {
                            if slab {
                                slab_frame(&mut wire, &pool, black_box(&payload), |bytes| {
                                    black_box(bytes);
                                })?;
                            } else if reusable {
                                let (_, mut next) = wire.conventional_blocks(
                                    black_box(&payload),
                                    true,
                                    false,
                                    9000,
                                    500,
                                )?;
                                loop {
                                    let packets = next(&mut buffers)?;
                                    if packets == 0 {
                                        break;
                                    }
                                    black_box(&buffers[..packets]);
                                }
                            } else {
                                black_box(wire.encode(black_box(&payload), true, 9000, 500)?);
                            }
                            count += 1;
                        }
                        if started.elapsed() >= Duration::from_millis(250) {
                            break;
                        }
                    }
                    samples.push(started.elapsed().as_secs_f64() * 1_000_000. / f64::from(count));
                }
                samples.sort_by(f64::total_cmp);
                let case = serde_json::json!({
                    "data_shards": shards, "payload_bytes": bytes, "encrypted": encrypted,
                    "reusable": reusable, "fec_percent": 20, "packets": packet_count,
                    "wire_bytes": wire_bytes, "first_frame_sha256": fingerprint,
                    "slab_first_frame_sha256": slab_fingerprint,
                    "slab_matches_scalar": slab_fingerprint == fingerprint,
                    "median_us": samples[3], "samples_us": samples,
                });
                eprintln!("{case}");
                cases.push(case);
            }
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "scope":"CPU frame packetization, FEC, optional AES-GCM and packet release; excludes capture, encode and UDP sending; seven 250 ms rounds per case",
            "storage": if slab { "slab" } else { "vectors" },
            "gfni": gfni_active(), "avx512_gfni": avx512_gfni_active(),
            "cases": cases,
        }))?
    );
    Ok(())
}
