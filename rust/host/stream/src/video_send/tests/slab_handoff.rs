//! Unit tests for whole-frame and GF(2^16) slab handoff, slab pooling,
//! slab-aware drop accounting, and `record_slab_mask`.

use super::super::*;
use super::*;

/// Flattens a prepared chunk of blocks into its per-packet datagrams.
fn packets(prepared: &Prepared) -> Vec<Vec<u8>> {
    let PreparedBlocks::Slabs(slabs) = &prepared.blocks else {
        panic!("whole-frame preparation must use PreparedBlocks::Slabs");
    };
    assert_eq!(slabs.len(), prepared.counts.len());
    let mut packets = Vec::new();
    for (slab, &count) in slabs.iter().zip(prepared.counts.iter()) {
        assert_eq!(slab.len(), count);
        for index in 0..count {
            packets.push(slab.packet(index).unwrap().to_vec());
        }
    }
    packets
}

/// Whole conventional frames (and early blocks) produce contiguous slabs
/// byte-identical to the scalar PacketBlock path, with the same layout.
#[test]
fn conventional_whole_and_early_slabs_match_the_scalar_path() {
    for early in [false, true] {
        let fixture = crate::state::test_support::Fixture::new();
        let session = fixture.session(
            fixture.client(0),
            butterpollo_session::session::Role::Stream,
        );
        let sender = Sender::packetizer_with(
            session.clone(),
            Instant::now(),
            handoff(packetizer(Some([7; 16]))),
            false,
            early,
        )
        .unwrap();
        let picture = keyframe(600);
        let bytes = picture.bytes.clone();
        submit_units(&sender, vec![picture]);
        let full_layout = packetizer(Some([7; 16])).block_layout(bytes.len());
        assert!(full_layout.len() >= 2, "a multi-block frame");
        let parts = if early { full_layout.len() } else { 1 };
        let mut actual: Vec<Vec<u8>> = Vec::new();
        let mut expected: Option<Vec<Vec<u8>>> = None;
        for index in 0..parts {
            let prepared = take_prepared(&sender);
            assert_eq!(
                prepared.stream.is_some(),
                early,
                "only early blocks are stream parts"
            );
            let expected_layout = if early {
                vec![full_layout[index]]
            } else {
                full_layout.clone()
            };
            assert_eq!(prepared.layout, expected_layout);
            if expected.is_none() {
                let header_bytes = butterpollo_media_policy::pyrowave::frame_header_bytes(
                    session.config.capture_timing,
                );
                let plan = prepared
                    .packetizer
                    .conventional_plan_for_header(bytes.len(), header_bytes);
                assert_eq!(plan.layout.to_vec(), full_layout);
                let options = session.frame_options(false, prepared.packetized);
                let mut scalar = prepared.packetizer.clone();
                let (_, mut next) = scalar
                    .conventional_blocks_planned_with_options(
                        &bytes,
                        prepared.idr,
                        prepared.after_invalidation,
                        prepared.timestamp,
                        prepared.processing,
                        &plan,
                        options,
                    )
                    .unwrap();
                let mut all = Vec::new();
                let mut block: PacketBlock = Vec::new();
                loop {
                    let filled = next(&mut block).unwrap();
                    if filled == 0 {
                        break;
                    }
                    all.extend(block[..filled].to_vec());
                }
                expected = Some(all);
            }
            actual.extend(packets(&prepared));
        }
        let expected = expected.unwrap();
        assert_eq!(actual, expected, "early={early}");
        assert_eq!(
            actual.iter().map(Vec::len).sum::<usize>(),
            actual.len() * (1024 + 16 + 32),
            "uniform encrypted packet stride"
        );
        assert!(actual.iter().all(|packet| packet.len() == 1072));
        assert_eq!(sender.next_wire_frame().unwrap(), 2);
    }
}

/// GF(2^16) whole frames also hand over contiguous slabs byte-identical to
/// the scalar PacketBlock GF(2^16) path.
#[test]
fn gf16_whole_frame_slabs_match_the_scalar_path() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = Session::new(
        fixture.launch(
            fixture.client(0),
            butterpollo_session::session::Role::Stream,
        ),
        butterpollo_media_policy::rtsp::Negotiated {
            fec_gf16: true,
            packet_size: 1024,
            ..Default::default()
        },
    );
    let sender = Sender::packetizer(
        session.clone(),
        Instant::now(),
        handoff(packetizer(None)),
        false,
    )
    .unwrap();
    let picture = keyframe(600);
    let bytes = picture.bytes.clone();
    submit_units(&sender, vec![picture]);
    let prepared = take_prepared(&sender);
    assert_eq!(prepared.stream, None);
    assert_eq!(prepared.layout.len(), prepared.counts.len());
    let actual = packets(&prepared);
    let fec = butterpollo_media_policy::fec_gf16::Gf16Fec::of(&prepared.packetizer);
    let mut scalar = prepared.packetizer.clone();
    let options = session.frame_options(false, prepared.packetized);
    let (_, gf_blocks, mut next) = scalar
        .gf16_blocks_with_options(
            &bytes,
            prepared.idr,
            prepared.after_invalidation,
            prepared.timestamp,
            prepared.processing,
            fec,
            options,
        )
        .unwrap();
    let layout: InlineBlocks<(usize, usize)> = gf_blocks
        .iter()
        .map(|block| (block.data, block.parity))
        .collect();
    assert_eq!(prepared.layout, layout);
    let mut expected = Vec::new();
    let mut block: PacketBlock = Vec::new();
    loop {
        let filled = next(&mut block).unwrap();
        if filled == 0 {
            break;
        }
        expected.extend(block[..filled].to_vec());
    }
    assert_eq!(actual, expected);
    assert_eq!(sender.next_wire_frame().unwrap(), 2);
}

/// Skipping a prepared whole P-frame detaches its slabs under the state lock
/// and returns them to the slot's slab pool outside it.
#[test]
fn skip_pending_returns_whole_frame_slabs_to_the_slot_pool() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let sender =
        Sender::packetizer(session, Instant::now(), handoff(packetizer(None)), false).unwrap();
    sender
        .submit(
            vec![frame(2)],
            peer(),
            Duration::ZERO,
            &mut Claims::default(),
        )
        .unwrap();
    {
        let state = wait_prepared(&sender);
        let ready = state.ready.as_ref().unwrap();
        assert!(!ready.idr);
        assert!(matches!(&ready.blocks, PreparedBlocks::Slabs(_)));
    }
    assert!(sender.skip_pending().unwrap() <= 1);
    assert!(
        sender.slot.take_slab().capacity_bytes() > 0,
        "the skipped frame's slab returned to the slot pool"
    );
    assert!(sender.slot.state.lock().unwrap().recycled.is_empty());
}

/// Slabs and packet blocks recycle into their own pools without mixing.
#[test]
fn prepared_blocks_recycle_slabs_and_blocks_into_separate_pools() {
    let mut state = empty_state();
    let pool = SlabPool::default();
    let mut slab = PacketSlab::new();
    slab.prepare(3, 128);
    let mut blocks: InlineBlocks<PacketBlock> = InlineBlocks::new();
    blocks.push(vec![vec![7; 128]; 2]);
    let mut spill = Vec::new();
    let detached = PreparedBlocks::Slabs(InlineBlocks::one(slab)).recycle(&mut state, &mut spill);
    assert!(spill.is_empty());
    assert!(state.recycled.is_empty());
    for slab in detached.unwrap() {
        pool.give(slab);
    }
    let returned = pool.take();
    assert_eq!(returned.len(), 3);
    assert_eq!(returned.stride(), 128);
    assert!(returned.capacity_bytes() >= 3 * 128);
    assert_eq!(pool.take().capacity_bytes(), 0);
    assert!(
        PreparedBlocks::Blocks(blocks)
            .recycle(&mut state, &mut spill)
            .is_none()
    );
    assert!(spill.is_empty());
    assert_eq!(state.recycled.len(), 1);
    assert_eq!(state.recycled[0].len(), 2);
    assert_eq!(pool.take().capacity_bytes(), 0);
}

/// A whole frame sent from hunks of slab data records the exact packets that
/// reached the socket in the send ledger, even with interior test drops, and
/// returns its slabs to the pool.
#[test]
fn slab_frame_interior_drops_record_exact_sent_packets_and_recycle_slabs() {
    use butterpollo_media_policy::stream_policy::SendDrop;

    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    session.transport_sent.enable(false);
    let now = Instant::now();
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket2::SockRef::from(&receiver)
        .set_recv_buffer_size(4 << 20)
        .unwrap();
    let peer = receiver.local_addr().unwrap();
    let mut sender =
        Sender::packetizer(session.clone(), now, handoff(packetizer(None)), false).unwrap();
    sender
        .submit(vec![frame(1)], peer, Duration::ZERO, &mut Claims::default())
        .unwrap();
    let (total_packets, start_sequence, layout) = {
        let state = wait_prepared(&sender);
        let ready = state.ready.as_ref().unwrap();
        assert!(matches!(&ready.blocks, PreparedBlocks::Slabs(_)));
        (
            ready.counts.iter().sum::<usize>(),
            ready.packetizer.sequence,
            ready.layout,
        )
    };
    assert!(layout.len() >= 2, "a multi-block frame");
    assert_eq!(
        total_packets,
        layout
            .iter()
            .map(|&(data, parity)| data + parity)
            .sum::<usize>()
    );
    let (spec, dropped) = (1..=200u64)
        .find_map(|seed| {
            let spec = format!("5:{seed}");
            let mut probe = SendDrop::parse(&spec).unwrap();
            let mut dropped = vec![false; total_packets];
            let mut any = false;
            for slot in &mut dropped {
                if probe.drops() {
                    *slot = true;
                    any = true;
                }
            }
            if !any {
                return None;
            }
            let mut at = 0;
            for &(data, parity) in layout.iter() {
                let lost = dropped[at..at + data + parity]
                    .iter()
                    .filter(|&&lost| lost)
                    .count();
                if lost > parity {
                    return None;
                }
                at += data + parity;
            }
            if dropped.iter().all(|&lost| lost) {
                return None;
            }
            Some((spec, dropped))
        })
        .expect("a deterministic partial loss seed within FEC parity");
    assert!(dropped.iter().any(|&lost| lost));
    assert!(dropped.iter().any(|&lost| !lost));
    let shared = sender.slot.clone();
    let s = session.clone();
    let config = fixture.host.config.read().unwrap().clone();
    let host = fixture.host.clone();
    sender.transport = Some(thread::spawn(move || {
        let result = transport::run_with(
            &shared,
            Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
            s,
            config,
            host,
            now,
            Instant::now(),
            Default::default(),
            SendDrop::parse(&spec),
            None,
            Default::default(),
        );
        shared.finish(result);
    }));
    let _ = sender.next_wire_frame().unwrap();
    let now_us = session.transport_sent.micros(Instant::now());
    receiver.set_nonblocking(true).unwrap();
    let mut received = Vec::new();
    let mut buffer = [0u8; 2048];
    loop {
        match receiver.recv(&mut buffer) {
            Ok(len) => received.push(buffer[..len].to_vec()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("receive failed: {error}"),
        }
    }
    let expected_ids: Vec<u16> = (0..total_packets)
        .filter(|&index| !dropped[index])
        .map(|index| start_sequence.wrapping_add(index as u32) as u16)
        .collect();
    let received_ids: Vec<u16> = received
        .iter()
        .map(|packet| u16::from_be_bytes([packet[2], packet[3]]))
        .collect();
    assert_eq!(received_ids, expected_ids);
    assert_eq!(
        session.stats.packets.load(Ordering::Relaxed),
        expected_ids.len() as u64
    );
    let wire_overhead = crate::video_send::peer_wire_overhead(false, peer);
    for (index, &was_dropped) in dropped.iter().enumerate() {
        let id = start_sequence.wrapping_add(index as u32) as u16;
        let entry = session.transport_sent.lookup(id, now_us);
        if was_dropped {
            assert_eq!(entry, None, "dropped packet {index} must not be recorded");
        } else {
            let (_, bytes) = entry.unwrap_or_else(|| panic!("sent packet {index} missing"));
            assert_eq!(bytes, (1040 + wire_overhead) as u32);
        }
    }
    assert!(
        sender.slot.state.lock().unwrap().recycled.is_empty(),
        "slab frame used no block pool"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut taken = Vec::new();
    loop {
        while taken.len() < layout.len() {
            let slab = sender.slot.take_slab();
            if slab.capacity_bytes() == 0 {
                break;
            }
            taken.push(slab);
        }
        if taken.len() == layout.len() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected {} recycled slabs, found {}",
            layout.len(),
            taken.len()
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(sender.slot.take_slab().capacity_bytes(), 0);
    sender.slot.recycle_slabs(taken);
}

/// A slab frame the socket refused completely reports host loss, requests a
/// recovery keyframe, pre-recorded the planned frame before block 0, and
/// recycles every slab.
#[test]
fn slab_frame_refused_completely_accounts_drops_and_recycles_slabs() {
    use butterpollo_media_policy::stream_policy::SendDrop;

    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    session.link_sent.set_live(true);
    let now = Instant::now();
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let peer = receiver.local_addr().unwrap();
    let mut sender =
        Sender::packetizer(session.clone(), now, handoff(packetizer(None)), false).unwrap();
    sender
        .submit(vec![frame(2)], peer, Duration::ZERO, &mut Claims::default())
        .unwrap();
    let (layout_len, planned) = {
        let state = wait_prepared(&sender);
        let ready = state.ready.as_ref().unwrap();
        assert!(matches!(&ready.blocks, PreparedBlocks::Slabs(_)));
        (ready.layout.len(), ready.planned_frame.unwrap())
    };
    let shared = sender.slot.clone();
    let s = session.clone();
    let config = fixture.host.config.read().unwrap().clone();
    let host = fixture.host.clone();
    sender.transport = Some(thread::spawn(move || {
        let result = transport::run_with(
            &shared,
            Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
            s,
            config,
            host,
            now,
            Instant::now(),
            Default::default(),
            SendDrop::parse("100:5"),
            None,
            Default::default(),
        );
        shared.finish(result);
    }));
    let _ = sender.next_wire_frame().unwrap();
    let mut buffer = [0u8; 2048];
    assert!(
        receiver.recv(&mut buffer).is_err(),
        "nothing reached the client"
    );
    assert_eq!(session.stats.packets.load(Ordering::Relaxed), 0);
    assert_eq!(
        session.stats.send_loss_recoveries.load(Ordering::Relaxed),
        1
    );
    let mut recorded = Vec::new();
    session
        .link_sent
        .drain(&mut 0, |wire_frame, packets, bytes, _| {
            recorded.push((wire_frame, packets, bytes));
        });
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(recorded[0], (1, planned.0 as u32, planned.1 as u32));
    assert_eq!(recorded[1], (1, 0, 0));
    assert!(sender.slot.state.lock().unwrap().recycled.is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut taken = Vec::new();
    while taken.len() < layout_len {
        let slab = sender.slot.take_slab();
        if slab.capacity_bytes() == 0 {
            assert!(
                Instant::now() < deadline,
                "expected {layout_len} recycled slabs, found {}",
                taken.len()
            );
            thread::sleep(Duration::from_millis(1));
            continue;
        }
        taken.push(slab);
    }
    assert_eq!(taken.len(), layout_len);
    assert_eq!(sender.slot.take_slab().capacity_bytes(), 0);
    sender.slot.recycle_slabs(taken);
}
