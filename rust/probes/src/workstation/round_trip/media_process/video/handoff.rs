//! Two simultaneous requests during a controller's live input and file upload.
//! Uses real loopback TLS, disposable files and a separate synthetic worker.

use super::super::super::{
    clipboard::{
        files_transport::{file_entry, payload, populated, target_for},
        rev,
    },
    handoff::Fixture,
};
use super::*;
use host::{
    provider::CoordinatorError,
    transfer::service::{Offer, Reply},
};
use nightjar_core::{
    work_clipboard::{self, Access, Format, Item},
    work_files::{self, Direction, MAX_CHUNK},
};
use nightjar_policy::workstation::windows::PointerAction;
use std::sync::{Barrier, Mutex, atomic::Ordering::SeqCst};

#[test]
fn racing_controllers_retire_held_input_and_staged_upload_exactly_once() {
    race(false, false);
}

#[test]
fn racing_controllers_cannot_take_over_after_a_lost_release_acknowledgement() {
    race(true, false);
}

#[test]
fn emergency_disconnect_cancels_handoff_held_input_and_partial_upload() {
    race(false, true);
}

fn race(lose_release: bool, emergency: bool) {
    let mut fx = Fixture::competing();
    let lookup = fx.lookup();
    let host = &mut fx.host;
    let owner = &fx.owner;
    let (mut feed, _) = input::open(&fx.calls, host, owner, 127);
    let mut tls = TcpPair::new(owner);
    let (mut client, stamp) = attach(owner);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        host,
        owner,
        &mut [&mut feed],
        &mut client,
        pending,
        false,
    );
    let key = client.focused().unwrap();
    advance(host, &mut feed);
    let packets = send(host, owner, &mut feed, &mut senders[0], 1500);
    let frame = receive(&Loopback::new(), &mut video, &client, key, &packets, 1);
    video
        .present(&mut client, frame, |_, f| f.data()[512] == 127)
        .unwrap();

    let (pending, req) = work_input::Pending::new(&mut client, key)
        .unwrap()
        .negotiate(&client, tls.client())
        .unwrap();
    let (input, reply) = tls
        .request(&req, |s, r, send| {
            senders[0].bind_input_tls(host, &mut feed, s, r, send)
        })
        .unwrap();
    let mut keys = pending.accept(&client, tls.client(), &reply).unwrap();

    // File consent, the offer and the upload all use the same connection as input.
    let board = client.begin_clipboard(stamp).unwrap();
    let grant = Access {
        write: true,
        files_write: true,
        ..Default::default()
    };
    let (pending, req) = work_clipboard::Pending::new(client.session(), board, grant)
        .unwrap()
        .negotiate(client.session(), tls.client())
        .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            host.bind_clipboard_tls(owner, s, r, send)
        })
        .unwrap();
    let mut clipboard = pending
        .accept(client.session(), tls.client(), &reply, rev(1))
        .unwrap();
    let data = payload(MAX_CHUNK + 64);
    let entry = file_entry(&data);
    let reference = work_files::reference(Direction::Upload, &entry, 25).unwrap();
    let record = clipboard
        .copy(client.session(), rev(2), Format::Files, |_, _| {
            Ok(Item::Files(vec![entry]))
        })
        .unwrap();
    host.paste_clipboard(owner, link, rev(1), &tls.send_to_server(&record))
        .unwrap();
    let offer = Offer {
        link,
        offer: clipboard.file_offer(client.session(), rev(2)).unwrap(),
        index: 0,
    };
    let stage = tempfile::tempfile().unwrap();
    let (target, source) = target_for(
        Direction::Upload,
        populated(&data),
        stage.try_clone().unwrap(),
    );
    let (pending, req) = work_files::Pending::new(client.session(), stamp, reference, source)
        .unwrap()
        .negotiate(client.session(), tls.client())
        .unwrap();
    let (job, reply) = tls
        .request(&req, |s, r, send| {
            host.begin_file_tls(owner, offer, target, s, r, send)
        })
        .unwrap();
    let mut upload = pending
        .accept(client.session(), tls.client(), &reply)
        .unwrap();
    let record = upload.upload(client.session()).unwrap();
    let Reply::Ack(ack) = host
        .receive_file(owner, job, &tls.send_to_server(&record))
        .unwrap()
    else {
        panic!()
    };
    upload
        .acknowledge(client.session(), &tls.send_to_client(&ack))
        .unwrap();
    assert_eq!(stage.metadata().unwrap().len(), MAX_CHUNK as u64);
    let down = client.queue_key(4, true).unwrap();
    let click = client
        .queue_pointer(key, input::VIEW, 320., 240., PointerAction::Down(1))
        .unwrap();
    for id in [down, click] {
        let record = keys.dispatch(&mut client, id).unwrap();
        assert_eq!(
            senders[0].dispatch_input(host, &mut feed, input, &tls.send_to_server(&record)),
            Ok(Outcome::Delivered)
        );
    }

    // The host serializes coordinator calls, but neither caller gets priority.
    let contenders = ["phone", "tablet"].map(|name| (name, lookup(name).unwrap()));
    let locked = Mutex::new(&mut *host);
    let ready = Barrier::new(2);
    let results = std::thread::scope(|scope| {
        contenders
            .map(|(name, (device, access))| {
                let (locked, ready) = (&locked, &ready);
                scope.spawn(move || {
                    ready.wait();
                    (
                        name,
                        locked.lock().unwrap().begin_paired_handoff(
                            owner,
                            device,
                            access,
                            host::PresentationId::new(),
                        ),
                    )
                })
            })
            .map(|join| join.join().unwrap())
    });
    let (winner, attempt) = match results {
        [(name, Ok(attempt)), (_, Err(CoordinatorError::Busy))]
        | [(_, Err(CoordinatorError::Busy)), (name, Ok(attempt))] => (name, attempt),
        _ => panic!("only one handoff may reserve the owner"),
    };
    let prompt = host.local_prompt(attempt).unwrap();
    assert_eq!(prompt.device_name.to_lowercase(), winner);
    let (window, mut decision) = host
        .prepare_local_approval(attempt, || true)
        .unwrap()
        .unwrap();
    assert!(decision.poll(host).is_pending());
    assert_eq!(host.file_transfer_count(), 1);
    assert_eq!(client.held_inputs().len(), 2);
    advance(host, &mut feed);
    let packets = send(host, owner, &mut feed, &mut senders[0], 3000);
    let frame = receive(&Loopback::new(), &mut video, &client, key, &packets, 2);
    video
        .present(&mut client, frame, |_, f| {
            f.data()[FRAME_LEN - 5..FRAME_LEN] == [1, 1, 1, 1, 0]
        })
        .unwrap();

    let up = client.queue_key(4, false).unwrap();
    let key_record = keys.dispatch(&mut client, up).unwrap();
    let file_record = upload.upload(client.session()).unwrap();
    tls.client.send(&key_record).unwrap();
    tls.client.send(&file_record).unwrap();
    fx.calls.media.lose_input_reply.store(lose_release, SeqCst);
    assert!(window.current());
    if emergency {
        let retained = host.owned_session().cloned();
        let stop = fx.access.interrupt().unwrap();
        assert!(!window.current());
        host.emergency_disconnect(&stop).unwrap();
        assert!(matches!(
            decision.poll(host),
            std::task::Poll::Ready(Err(_))
        ));
        assert_eq!(fx.calls.media.reaped.load(SeqCst), 1);
        assert_eq!(host.file_transfer_count(), 0);
        assert_eq!(stage.metadata().unwrap().len(), 0);
        let late = tls.server.receive().unwrap();
        assert!(
            senders[0]
                .dispatch_input(host, &mut feed, input, &late)
                .is_err()
        );
        assert!(
            host.receive_file(owner, job, &tls.server.receive().unwrap())
                .is_err()
        );
        assert_eq!(host.owned_session(), retained.as_ref());
        assert!(!fx.calls.signed_out.load(SeqCst));
        return;
    }
    window.allow_once();
    let std::task::Poll::Ready(Ok(approval)) = decision.poll(host) else {
        panic!("winning handoff lost approval");
    };
    let result = host.complete_paired_start(attempt, Some(approval), || lookup(winner));
    assert!(!fx.calls.media.lose_input_reply.load(SeqCst));
    assert_eq!(fx.calls.media.reaped.load(SeqCst), 1);
    assert_eq!(host.file_transfer_count(), 0);
    assert_eq!(stage.metadata().unwrap().len(), 0);
    let delayed = tls.server.receive().unwrap();
    assert!(
        senders[0]
            .dispatch_input(host, &mut feed, input, &delayed)
            .is_err()
    );
    assert!(
        host.receive_file(owner, job, &tls.server.receive().unwrap())
            .is_err()
    );
    assert_eq!(client.held_inputs().len(), 1);
    if lose_release {
        assert!(matches!(result, Err(CoordinatorError::CleanupFailed(_))));
        assert!(host.has_pending_cleanup());
        assert_eq!(host.workstation().unwrap().owner(), None);
        assert!(host.published_frame().is_none());
        assert_eq!(host.workstation().unwrap().attachments().count(), 0);
        client.connection_lost();
    } else {
        let live = result.unwrap();
        assert_eq!(host.workstation().unwrap().owner(), Some(winner));
        assert_eq!(host.workstation().unwrap().attachments().count(), 1);
        client
            .handoff(live.attachment.generation, stamp.selection_revision)
            .unwrap();
        assert!(
            host.queue(&live.attachment, host::ActionKind::Input)
                .is_ok()
        );
    }
    assert!(client.held_inputs().is_empty());
    assert!(client.snapshot().is_none());
    assert!(upload.resume(client.session(), stamp).is_err());
    assert_eq!(fx.calls.connected.load(SeqCst), 1);
    assert_eq!(fx.calls.bound.load(SeqCst), 1);
}
