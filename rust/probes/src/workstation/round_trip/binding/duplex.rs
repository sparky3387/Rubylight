//! Exercise simultaneous Work clipboard writes over two bounded TCP buffers.
//! Both endpoints share the test thread, as a pair of polling event loops.

use super::tls::Sockets;
use rubylight_wire::{
    work_bind::{
        Error, Invitation, Request, Route, Service,
        transport::{ClientTransport, ServerTransport, Transport},
    },
    work_clipboard::{self, Access, Channel, Item},
};
use std::time::{Duration, Instant};

const GENERATION: u64 = 29;
const TIMEOUT: Duration = Duration::from_secs(12);

struct Side<B> {
    socket: Transport<B>,
    clip: Channel,
    route: Route,
}

fn peers() -> (Side<super::Client>, Side<super::Server>) {
    let sockets = Sockets::constrained();
    let mut client = ClientTransport::new(
        sockets.client,
        &sockets.server_der,
        "work",
        GENERATION,
        TIMEOUT,
    )
    .unwrap();
    let mut server = ServerTransport::new(
        sockets.server,
        &sockets.client_der,
        "work",
        GENERATION,
        TIMEOUT,
    )
    .unwrap();
    let request = work_clipboard::Request {
        challenge: [7; 16],
        directions: Access {
            read: true,
            write: true,
            ..Default::default()
        },
    };
    let (pending, message) = client
        .binding()
        .unwrap()
        .begin(Request::InterleavedClipboard(request))
        .unwrap();
    client.send(&message).unwrap();
    server.receive().unwrap();
    let send = server
        .respond(|tls, bytes, send| {
            let (channel, reply) = tls
                .receive("work", GENERATION, bytes)?
                .clipboard([8; 16], request.directions)?;
            send(&reply).then_some(channel).ok_or(Error::Unavailable)
        })
        .unwrap();
    let reply = client.receive().unwrap();
    let Invitation::Clipboard(invite) = client.binding().unwrap().finish(pending, &reply).unwrap()
    else {
        panic!()
    };
    let receive = invite.accept("work", GENERATION, request).unwrap();
    let route = client.route(Service::Clipboard).unwrap().clone();
    let other = server.route(Service::Clipboard).unwrap().clone();
    (
        Side {
            socket: client,
            clip: receive,
            route,
        },
        Side {
            socket: server,
            clip: send,
            route: other,
        },
    )
}

#[test]
fn simultaneous_images_make_progress_even_with_full_send_buffers() {
    let (mut client, mut host) = peers();
    let image = |color| Item::Image {
        width: 512,
        height: 512,
        rgba: vec![color; 512 * 512 * 4],
    };
    let up = image(0x5c);
    let down = image(0xf3);
    let upload = client
        .socket
        .queue_clipboard(&client.route, client.clip.seal(&up).unwrap())
        .unwrap();
    let download = host
        .socket
        .queue_clipboard(&host.route, host.clip.seal(&down).unwrap())
        .unwrap();
    // There are 65 pieces in each direction. Withhold all reads at first.
    // Once both TCP send buffers fill, neither side can rely on another
    // thread to make progress for it.
    for _ in 0..80 {
        assert!(
            !client
                .socket
                .flush_clipboard(&client.route, &upload)
                .unwrap()
        );
        assert!(!host.socket.flush_clipboard(&host.route, &download).unwrap());
    }
    let mut sent_up = false;
    let mut sent_down = false;
    let mut at_host = false;
    let mut at_client = false;
    let until = Instant::now() + TIMEOUT;
    while !(sent_up && sent_down && at_host && at_client) {
        assert!(Instant::now() < until);
        if !sent_up {
            sent_up = client
                .socket
                .flush_clipboard(&client.route, &upload)
                .unwrap();
        }
        if !sent_down {
            sent_down = host.socket.flush_clipboard(&host.route, &download).unwrap();
        }
        if let Some(record) = host.socket.receive_if_ready().unwrap() {
            assert!(!at_host);
            assert_eq!(host.clip.open(&record).unwrap(), up);
            at_host = true;
        }
        if let Some(record) = client.socket.receive_if_ready().unwrap() {
            assert!(!at_client);
            assert_eq!(client.clip.open(&record).unwrap(), down);
            at_client = true;
        }
        std::thread::yield_now();
    }
    assert!(client.socket.receive_deadline().is_none());
    assert!(host.socket.receive_deadline().is_none());
}

#[test]
fn previous_ticket_cannot_advance_a_second_selection_on_the_same_route() {
    let (mut client, mut host) = peers();
    let first = Item::Text("one".into());
    let second = Item::Text("two".into());
    let ticket = client
        .socket
        .queue_clipboard(&client.route, client.clip.seal(&first).unwrap())
        .unwrap();
    assert_eq!(
        client.socket.can_queue_clipboard(&client.route),
        Err(Error::Conflict)
    );
    assert!(
        client
            .socket
            .flush_clipboard(&client.route, &ticket)
            .unwrap()
    );
    assert_eq!(
        host.clip.open(&host.socket.receive().unwrap()).unwrap(),
        first
    );
    let sealed = client.clip.seal(&second).unwrap();
    assert_eq!(client.socket.send(&sealed), Err(Error::Denied));
    let fresh = client
        .socket
        .queue_clipboard(&client.route, sealed)
        .unwrap();
    assert_eq!(
        client.socket.flush_clipboard(&client.route, &ticket),
        Err(Error::Stale)
    );
    assert_eq!(
        client.socket.flush_clipboard(&host.route, &fresh),
        Err(Error::Stale)
    );
    assert!(host.socket.receive_if_ready().unwrap().is_none());
    assert!(
        client
            .socket
            .flush_clipboard(&client.route, &fresh)
            .unwrap()
    );
    assert_eq!(
        host.clip.open(&host.socket.receive().unwrap()).unwrap(),
        second
    );
}
