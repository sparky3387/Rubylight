//! Unit tests for block-by-block whole-frame handoff, recovery lead progress, and packet block pooling.

use super::super::*;
use super::*;

/// Review 2026-11-07: the sender thread (031dc57e5) built every block of a
/// whole frame before the first left. An idle sender gets each block as it
/// is built, as parts of one frame that counts once in the backlog, and the
/// first part carries the frame's wire bytes for the recovery estimate.
#[test]
fn an_idle_sender_gets_a_whole_frame_block_by_block() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let sender = early_sender(session);
    submit_units(&sender, vec![keyframe(600)]);
    let first = take_prepared(&sender);
    assert_eq!(
        (first.stream, first.whole, first.idr, first.wire_frame),
        (
            Some(Part {
                first: true,
                last: false
            }),
            true,
            true,
            1
        )
    );
    let layout = first.packetizer.block_layout(600 * 1008);
    assert!(layout.len() >= 3, "600 shards take three blocks or more");
    assert_eq!(first.layout, vec![layout[0]]);
    assert_eq!(first.counts, vec![layout[0].0 + layout[0].1]);
    let packets: usize = layout.iter().map(|(data, parity)| data + parity).sum();
    assert_eq!(
        first.frame_wire_bytes,
        Some(packets * (1040 + butterpollo_media_policy::network_pacing::overhead(false)))
    );
    match &first.blocks {
        PreparedBlocks::Slabs(slabs) => {
            assert_eq!(slabs.len(), 1);
            assert_eq!(slabs[0].stride(), 1040);
            assert_eq!(slabs[0].len(), first.counts[0]);
        }
        PreparedBlocks::Blocks(_) => panic!("whole frame must be prepared as a slab"),
    }
    // The paced sender sends block 0 while the packetizer hands over block 1
    // and waits to hand over block 2: one frame in the backlog, not three.
    {
        let mut state = sender.slot.state.lock().unwrap();
        state.transmitting = true;
        state.transmitting_frame = Some(first.wire_frame);
    }
    {
        let state = wait_prepared(&sender);
        assert!(state.whole_open);
        assert_eq!(state.whole_open_frame, Some(first.wire_frame));
        assert_eq!(state.backlog().unwrap(), 1);
        assert_eq!(state.claim_backlog(None).unwrap(), 2, "a keyframe");
    }
    {
        let mut state = sender.slot.state.lock().unwrap();
        state.transmitting = false;
        state.transmitting_frame = None;
    }
    for (index, block) in layout.iter().enumerate().skip(1) {
        let part = take_prepared(&sender);
        assert_eq!(
            (part.stream, part.frame_wire_bytes, part.counts),
            (
                Some(Part {
                    first: false,
                    last: index + 1 == layout.len()
                }),
                None,
                InlineBlocks::one(block.0 + block.1)
            )
        );
    }
    assert_eq!(sender.next_wire_frame().unwrap(), 2);
    // Block 0 of the next frame enqueues even while the previous frame is
    // still transmitting; the packetizer waits in the slot for the sender.
    {
        let mut state = sender.slot.state.lock().unwrap();
        state.transmitting = true;
        state.transmitting_frame = Some(1);
    }
    submit_units(&sender, vec![frame(2)]);
    let whole = take_prepared(&sender);
    assert_eq!(
        (
            whole.stream.map(|part| part.first),
            whole.whole,
            whole.frame_wire_bytes.is_some()
        ),
        (Some(true), true, true)
    );
    {
        let mut state = sender.slot.state.lock().unwrap();
        state.transmitting = false;
        state.transmitting_frame = None;
    }
}

/// Every packet of a frame sent block by block reaches the client in order,
/// and the frame is timed once, as a whole frame and not a streamed one.
#[test]
fn a_whole_frame_sent_block_by_block_arrives_whole_and_is_timed_once() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver.set_read_timeout(Some(WAIT)).unwrap();
    // Keep room for the whole frame (600 data packets plus parity) even if
    // the test reader is descheduled until after the sender has finished.
    socket2::SockRef::from(&receiver)
        .set_recv_buffer_size(4 << 20)
        .unwrap();
    let mut config = fixture.host.config.read().unwrap().clone();
    config
        .values
        .insert("packet_pacing".into(), "100000".into());
    let sender = Sender::new(
        Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
        session.clone(),
        config,
        fixture.host.clone(),
        Instant::now() - Duration::from_millis(500),
        handoff(packetizer(None)),
    )
    .unwrap();
    let (sink, rows) = butterpollo_media_policy::timing_record::channel(8);
    *session.timing_record.write().unwrap() = Some(Arc::new(sink));
    let now = Instant::now();
    let mut claims = Claims::default();
    claims.push(Claim {
        key: now,
        presented: now,
        detected: now,
        acquired: now,
        published: now,
        claimed: now,
        submitted: now,
        ready: now,
    });
    let mut picture = keyframe(600);
    picture.presentation = Some(now);
    sender
        .submit_tick(
            vec![picture],
            receiver.local_addr().unwrap(),
            Duration::ZERO,
            &mut claims,
            now,
        )
        .unwrap();
    let mut buffer = [0; 2048];
    let mut sequences = Vec::new();
    while let Ok(len) = receiver.recv(&mut buffer) {
        assert_eq!(len, 1040);
        sequences.push(u16::from_be_bytes(buffer[2..4].try_into().unwrap()));
        receiver
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
    }
    assert!(sequences.len() > 255, "more than block 0");
    assert_eq!(
        sequences.len() as u64,
        session.stats.packets.load(Ordering::Relaxed)
    );
    for pair in sequences.windows(2) {
        assert_eq!(pair[1], pair[0].wrapping_add(1));
    }
    let row = rows.recv_timeout(WAIT).unwrap();
    assert_eq!(row.wire_frame, 1);
    assert_eq!((row.first_unit_us, row.early_blocks), (None, None));
    assert!(rows.try_recv().is_err());
    assert_eq!(sender.next_wire_frame().unwrap(), 2);
}

/// Review 2026-11-07: a keyframe sent block by block closed admission at
/// every block boundary, and the packetizer's claim held it closed until the
/// last block was queued. From its first part the remaining-time estimate
/// decides, across all of its parts.
#[test]
fn a_keyframe_sent_block_by_block_opens_admission_at_its_lead_across_parts() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let sender = early_sender(session);
    let lead = Some(Duration::from_millis(4));
    sender.claim_backlog(lead).unwrap();
    submit_units(&sender, vec![keyframe(600)]);
    let slot = &sender.slot;
    let mut seen = Vec::new();
    slot.transmit(|frame| {
        let Some(frame) = frame else {
            return Ok(false);
        };
        let part = frame.stream.unwrap();
        {
            let state = slot.state.lock().unwrap();
            seen.push((
                part.first,
                state.backlog().unwrap(),
                state.claim_backlog(lead).unwrap(),
            ));
        }
        if part.first {
            assert!(slot.recovery_progress(Some(Duration::from_millis(1))));
        }
        if part.last {
            slot.stop();
        }
        Ok(false)
    })
    .unwrap();
    assert!(seen.len() >= 3, "600 shards take three blocks or more");
    assert_eq!(seen[0], (true, 1, 2), "closed until the estimate");
    for &later in &seen[1..] {
        assert_eq!(later, (false, 1, 1), "open at the lead");
    }
}

/// Keyframe progress wakes the stream thread when the remaining time
/// crosses its lead, either way, and not on the batches in between.
#[test]
fn recovery_progress_stays_quiet_until_the_lead_is_crossed() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let sender = early_sender(session);
    let ms = |ms| Some(Duration::from_millis(ms));
    sender.claim_backlog(ms(4)).unwrap();
    assert!(
        !sender.slot.recovery_progress(ms(1)),
        "no keyframe in flight"
    );
    sender.slot.state.lock().unwrap().transmitting_keyframe = true;
    let woke: Vec<_> = [ms(10), ms(6), ms(5), ms(4), ms(3), ms(1), None, ms(9)]
        .into_iter()
        .map(|remaining| sender.slot.recovery_progress(remaining))
        .collect();
    assert_eq!(woke, [false, false, false, true, false, false, true, false]);
}

/// The estimate counts a whole frame sent block by block once, from its
/// first part; a streamed frame part by part.
#[test]
fn the_recovery_estimate_counts_a_whole_frame_from_its_first_part() {
    use super::super::transport::count_remaining;
    let whole = count_remaining((0, false), 1_000, Some(3_000));
    assert_eq!(whole, (3_000, true));
    assert_eq!(count_remaining(whole, 1_000, None), (3_000, true));
    let streamed = count_remaining((0, false), 1_000, None);
    assert_eq!(streamed, (1_000, false));
    assert_eq!(count_remaining(streamed, 1_200, None), (2_200, false));
}

/// A block that does not match the frame's layout gives up the frame after
/// its first block went out: the error comes back, the rest is not queued,
/// its buffers are recycled, and a sender waiting for the next block no
/// longer holds a keyframe in flight.
#[test]
fn a_whole_frame_given_up_part_way_queues_no_more_blocks() {
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let sender = early_sender(session);
    let slot = &sender.slot;
    let picture = keyframe(600);
    let mut wire = packetizer(None);
    let mut layout = wire.block_layout(picture.bytes.len());
    assert!(layout.len() >= 3);
    layout[1].1 += 1;
    let plan = butterpollo_media_policy::packet::ConventionalPlan {
        layout: layout.iter().copied().collect(),
        percentage: wire.conventional_plan(picture.bytes.len()).percentage,
    };
    let template = wire.clone();
    let now = Instant::now();
    let make = |blocks, counts, block, part, planned: Option<(usize, usize)>| Prepared {
        blocks: PreparedBlocks::Slabs(blocks),
        counts,
        layout: InlineBlocks::one(block),
        packetizer: template.clone(),
        wire_frame: 1,
        idr: true,
        after_invalidation: false,
        frame_cap_bytes: None,
        cap_target_bytes: None,
        reencoded: false,
        fec_limited: false,
        payload_bytes: picture.bytes.len(),
        peer: peer(),
        claimed: now,
        polled: now,
        last_polled: now,
        early_blocks: 0,
        packetized: now,
        prepared: now,
        latency: 0,
        processing: 0,
        age: 0,
        claim: None,
        timestamp: 0,
        stream: Some(part),
        whole: true,
        frame_wire_bytes: planned.map(|(_, wire_bytes)| wire_bytes),
        planned_frame: planned,
    };
    let dropped = std::thread::scope(|scope| {
        let send = scope.spawn(|| {
            early::send(
                slot,
                &mut wire,
                &picture,
                0,
                0,
                &layout,
                &plan,
                Default::default(),
                peer(),
                make,
            )
            .unwrap()
        });
        // The sender takes block 0 and waits for block 1.
        let first = take_prepared(&sender);
        assert!(first.stream.unwrap().first);
        let mut state = slot.state.lock().unwrap();
        state.whole_open = true;
        state.transmitting_keyframe = true;
        state.transmitting_remaining = Some(Duration::from_millis(1));
        drop(state);
        send.join().unwrap()
    });
    let error = dropped.expect("the frame was given up");
    assert!(format!("{error:#}").contains("block layout"), "{error:#}");
    slot.abandon_whole();
    {
        let state = slot.state.lock().unwrap();
        assert!(state.ready.is_none());
        assert!(!state.whole_open && !state.transmitting_keyframe);
        assert_eq!(state.transmitting_remaining, None);
        assert!(
            state.recycled.is_empty(),
            "slab blocks leave the block pool"
        );
    }
    let recycled = slot.take_slab();
    assert!(
        recycled.capacity_bytes() > 0,
        "block 1's slab returned to the slab pool"
    );
}
/// Whole frames and blocks sent one at a time draw on one pool: after warm-up,
/// alternating cycles allocate no block and the pool stays within its cap.
#[test]
fn block_pool_serves_whole_and_block_by_block_frames_without_allocating() {
    let mut state = empty_state();
    let mut misses = 0;
    // A whole frame of four blocks stays in flight for two more frames; a
    // block-by-block frame is one block, recycled as soon as it is sent.
    let mut in_flight = std::collections::VecDeque::new();
    let mut warmed_up = None;
    for round in 0..24 {
        if round % 2 == 0 {
            let frame: Vec<_> = (0..4)
                .map(|_| build_block(&mut state, &mut misses))
                .collect();
            in_flight.push_back(frame);
            if in_flight.len() > 2 {
                let mut spill = Vec::new();
                state.recycle(in_flight.pop_front().unwrap(), &mut spill);
                assert!(spill.is_empty());
            }
        } else {
            let block = build_block(&mut state, &mut misses);
            let mut spill = Vec::new();
            state.recycle(vec![block], &mut spill);
            assert!(spill.is_empty());
        }
        assert!(state.recycled.len() <= RECYCLED_BLOCKS);
        if round == 6 {
            warmed_up = Some(misses);
        }
    }
    assert!(misses > 0, "the first cycles must allocate");
    assert_eq!(warmed_up, Some(misses), "blocks allocated after warm-up");
    assert!(!state.recycled.is_empty());
}

/// Blocks past the cap are handed back for the caller to free outside the lock,
/// and the pool keeps exactly its cap.
#[test]
fn block_pool_hands_blocks_past_its_cap_to_the_caller() {
    let mut state = empty_state();
    let mut misses = 0;
    let blocks: Vec<_> = (0..RECYCLED_BLOCKS + 4)
        .map(|_| build_block(&mut state, &mut misses))
        .collect();
    let mut spill = Vec::new();
    state.recycle(blocks, &mut spill);
    assert_eq!(state.recycled.len(), RECYCLED_BLOCKS);
    assert_eq!(spill.len(), 4);
}

#[test]
fn block_pool_trims_oversized_gf16_burst_blocks_and_clears_on_finish() {
    use butterpollo_media_policy::packet::{RECYCLED_BLOCK_MAX_PACKETS, RECYCLED_POOL_MAX_PACKETS};

    let mut state = empty_state();
    let burst: PacketBlock = (0..RECYCLED_BLOCK_MAX_PACKETS + 200)
        .map(|_| vec![0u8; 64])
        .collect();
    let mut spill = Vec::new();
    state.recycle(vec![burst], &mut spill);
    assert_eq!(state.recycled.len(), 1);
    assert_eq!(state.recycled[0].len(), RECYCLED_BLOCK_MAX_PACKETS);
    assert_eq!(spill.len(), 1);
    assert_eq!(spill[0].len(), 200);

    // Further full-sized blocks stop entering once RECYCLED_POOL_MAX_PACKETS is reached.
    let max_full = RECYCLED_POOL_MAX_PACKETS / RECYCLED_BLOCK_MAX_PACKETS;
    let mut spill_all = Vec::new();
    for _ in 0..max_full + 2 {
        let block: PacketBlock = (0..RECYCLED_BLOCK_MAX_PACKETS)
            .map(|_| vec![0u8; 32])
            .collect();
        state.recycle(vec![block], &mut spill_all);
    }
    assert_eq!(state.recycled.len(), max_full);
    assert_eq!(spill_all.len(), 3);

    // Slot::finish drops all recycled blocks immediately on stream teardown.
    let slot = Slot {
        state: Mutex::new(state),
        recovery_lead_nanos: AtomicU64::new(slot::NO_RECOVERY_LEAD),
        slabs: SlabPool::default(),
        changed: Condvar::new(),
        ready_changed: Condvar::new(),
        ready_signal: butterpollo_win_graphics::timing::Signal::new().unwrap(),
        stop: AtomicBool::new(false),
        stop_signal: butterpollo_win_graphics::timing::Signal::new().unwrap(),
        stream_id: "teardown".into(),
    };
    slot.finish(Ok(()));
    assert!(slot.state.lock().unwrap().recycled.is_empty());
}

#[test]
fn gf16_frame_past_four_blocks_sends_early_blocks_without_panic_and_prerecords_link_rate() {
    let fixture = crate::state::test_support::Fixture::new();
    let negotiated = butterpollo_media_policy::rtsp::Negotiated {
        fec_gf16: true,
        packet_size: 256,
        ..Default::default()
    };
    let session = Session::new(
        fixture.launch(
            fixture.client(0),
            butterpollo_session::session::Role::Stream,
        ),
        negotiated,
    );
    let slice = butterpollo_media_policy::fec_gf16::slice_bytes(256).unwrap();
    let payload_len = 2050 * slice - 8;
    let fec_percent = session.video_fec_percent(true, payload_len);
    let gf_blocks = butterpollo_media_policy::fec_gf16::plan(
        2050,
        butterpollo_media_policy::fec_gf16::Gf16Fec {
            percentage: fec_percent,
            minimum: 2,
        },
    )
    .unwrap();
    assert_eq!(
        gf_blocks.len(),
        5,
        "2050 shards split into 5 GF(2^16) blocks"
    );
    let total_packets: usize = gf_blocks.iter().map(|b| b.data + b.parity).sum();
    let total_wire =
        total_packets * (256 + 16 + butterpollo_media_policy::network_pacing::overhead(false));
    let make_picture = || Encoded {
        framing: None,
        bytes: vec![0x5Au8; payload_len],
        unit: butterpollo_win_graphics::encoder::Unit::Whole,
        idr: true,
        after_invalidation: false,
        ltr_marked: false,
        frame_cap_bytes: None,
        reencoded: false,
        frame_cap_target: None,
        latency: None,
        ready_at: None,
        presentation: None,
    };

    // Part 1: packetizer produces 5 early-block parts (first carries `planned_frame`),
    // also while the previous frame is still transmitting.
    let mut wire = packetizer(None);
    wire.packet_size = 256;
    let sender = Sender::packetizer_with(
        session.clone(),
        Instant::now(),
        handoff(wire.clone()),
        false,
        true,
    )
    .unwrap();
    submit_units(&sender, vec![make_picture()]);
    for (index, block) in gf_blocks.iter().enumerate() {
        let part = take_prepared(&sender);
        assert_eq!(
            part.stream,
            Some(Part {
                first: index == 0,
                last: index + 1 == gf_blocks.len(),
            })
        );
        assert_eq!(part.layout, InlineBlocks::one((block.data, block.parity)));
        assert_eq!(
            part.planned_frame,
            (index == 0).then_some((total_packets, total_wire))
        );
        assert_eq!(part.frame_wire_bytes, (index == 0).then_some(total_wire));
    }
    assert_eq!(sender.next_wire_frame().unwrap(), 2);

    // Block 0 enqueues while transmitting; the rest follow block by block.
    {
        let mut state = sender.slot.state.lock().unwrap();
        state.transmitting = true;
        state.transmitting_frame = Some(1);
    }
    submit_units(&sender, vec![make_picture()]);
    for (index, block) in gf_blocks.iter().enumerate() {
        let part = take_prepared(&sender);
        assert_eq!(
            part.stream,
            Some(Part {
                first: index == 0,
                last: index + 1 == gf_blocks.len(),
            })
        );
        assert_eq!(part.blocks.len(), 1);
        assert_eq!(part.layout, InlineBlocks::one((block.data, block.parity)));
        assert_eq!(
            part.planned_frame,
            (index == 0).then_some((total_packets, total_wire))
        );
        assert_eq!(part.frame_wire_bytes, (index == 0).then_some(total_wire));
    }
    {
        let mut state = sender.slot.state.lock().unwrap();
        state.transmitting = false;
        state.transmitting_frame = None;
    }
    drop(sender);

    // Part 2: full `Sender::new` with `video_send_early_blocks = true` transmits all 5 blocks
    // through `SendLoss::push_block` without panicking and pre-records `LinkRate` before block 0.
    session.link_sent.set_live(true);
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let recv_addr = receiver.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let drain_done = done.clone();
    let drain = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let mut received = 0usize;
        while !drain_done.load(Ordering::Acquire) {
            if receiver.recv(&mut buf).is_ok() {
                received += 1;
            }
        }
        while receiver.recv(&mut buf).is_ok() {
            received += 1;
        }
        received
    });

    let mut config = fixture.host.config.read().unwrap().clone();
    config
        .values
        .insert("video_send_early_blocks".into(), "true".into());
    config
        .values
        .insert("packet_pacing".into(), "400000".into());
    let sender = Sender::new(
        Arc::new(ReplySocket::bind("127.0.0.1:0").unwrap()),
        session.clone(),
        config,
        fixture.host.clone(),
        Instant::now() - Duration::from_millis(200),
        handoff(wire),
    )
    .unwrap();
    sender
        .submit(
            vec![make_picture()],
            recv_addr,
            Duration::ZERO,
            &mut Claims::default(),
        )
        .unwrap();
    assert_eq!(sender.next_wire_frame().unwrap(), 2);
    drop(sender);
    done.store(true, Ordering::Release);
    let received = drain.join().unwrap();
    assert!(received > 0);

    let mut recorded = Vec::new();
    session
        .link_sent
        .drain(&mut 0, |wire_frame, packets, bytes, _| {
            recorded.push((wire_frame, packets, bytes));
        });
    assert_eq!(
        recorded.len(),
        2,
        "expected LinkRate pre-record on first early block plus final reconcile: {recorded:?}"
    );
    assert_eq!(recorded[0], (1, total_packets as u32, total_wire as u32));
    assert_eq!(recorded[1].0, 1);
    assert!(recorded[1].1 > 0);
}

/// Regression (HSM-01): when Frame N is still transmitting while Frame N+1
/// opens `whole_open` (early-block mode), `backlog()` must count 2 (not 1),
/// holding admission at the 2-frame ceiling until Frame N finishes.
#[test]
fn early_block_frame_counts_two_while_previous_frame_is_transmitting() {
    // 1. State-level check: same wire frame counts 1, earlier transmitting frame counts 2.
    let mut state = empty_state();
    state.transmitting = true;
    state.transmitting_frame = Some(7);
    assert!(state.try_open_whole(7));
    assert_eq!(state.backlog().unwrap(), 1);
    assert!(state.try_open_whole(8));
    assert_eq!(state.backlog().unwrap(), 2);
    state.pending = Some(Frame {
        encoded: frame(9),
        peer: peer(),
        claimed: Instant::now(),
        polled: Instant::now(),
        latency: Duration::ZERO,
        processing_started: Instant::now(),
        skipped: 0,
        dvr_discontinuity: false,
        claim: None,
        slice_blocks: 0,
    });
    assert_eq!(state.backlog().unwrap(), 3);

    // 2. End-to-end Slot::transmit + early-block packetizer check.
    let fixture = crate::state::test_support::Fixture::new();
    let session = fixture.session(
        fixture.client(0),
        butterpollo_session::session::Role::Stream,
    );
    let sender = early_sender(session);
    let slot = sender.slot.clone();
    let (in_tx, in_rx) = mpsc::channel();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let transport = thread::spawn(move || {
        slot.transmit(|part| {
            let Some(part) = part else {
                return Ok(false);
            };
            in_tx.send(part.wire_frame).unwrap();
            rel_rx.recv_timeout(WAIT)?;
            Ok(false)
        })
    });

    // Frame 1 (1 block) enters `transmit` and stays held while Frame 2 opens `whole_open`.
    submit_units(&sender, vec![frame(10)]);
    assert_eq!(in_rx.recv_timeout(WAIT).unwrap(), 1);
    assert_eq!(sender.backlog().unwrap(), 1);

    // Frame 2 (multi-block) opens `whole_open` and enqueues block 0 while Frame 1 transmits.
    let mut second = unit(butterpollo_win_graphics::encoder::Unit::Whole, 400, 2);
    second.frame_cap_bytes = None;
    submit_units(&sender, vec![second]);
    {
        let state = wait_prepared(&sender);
        assert!(state.transmitting);
        assert_eq!(state.transmitting_frame, Some(1));
        assert!(state.whole_open);
        assert_eq!(state.whole_open_frame, Some(2));
        assert_eq!(state.backlog().unwrap(), 2);
        assert_eq!(state.claim_backlog(None).unwrap(), 2);
    }

    // Releasing Frame 1 drops backlog to 1 while Frame 2 continues transmitting.
    rel_tx.send(()).unwrap();
    assert_eq!(in_rx.recv_timeout(WAIT).unwrap(), 2);
    sender.slot.stop();
    let _ = rel_tx.send(());
    transport.join().unwrap().unwrap();
}
