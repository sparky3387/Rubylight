//! The device-drawn cursor on the control stream (`butterpollo_input_policy::client_cursor`):
//! the device's request (0x5540), the pointer's shapes (0x5541, reliable, the newest at most
//! every 16 ms) and its positions (0x5542 version 1, unreliable) or, for automatic mouse mode,
//! its whole state (0x5542 version 2). For a state session every pass also reads Windows' own
//! cursor and clip from the injector (`GetCursorInfo` and `GetClipCursor`), on the control
//! loop's existing cadence, never on the frame path.

use super::super::*;
use super::peer::ControlPeer;
use super::socket::ControlSocket;
use butterpollo_input_policy::client_cursor::{
    CURSOR_POSITION_MESSAGE_TYPE as POSITION, CURSOR_SHAPE_MESSAGE_TYPE as SHAPE,
    CURSOR_SHAPE_REQUEST_MESSAGE_TYPE, OsCursor,
};

/// How a cursor message goes on channel 0.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Reliable,
    /// Unreliable and unsequenced: never queued behind a 64 KB shape on the reliable channel.
    Unreliable,
}

/// Handles a cursor shape request (0x5540). Returns `true` if `kind` was one.
pub(super) fn handle_cursor_packet(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    kind: u16,
    payload: &[u8],
) -> bool {
    if kind != CURSOR_SHAPE_REQUEST_MESSAGE_TYPE {
        return false;
    }
    // The device draws the cursor: the stream leaves it out of the video, and the pass
    // below sends its shapes.
    let Ok(config) = p.config(h, s) else {
        return true;
    };
    let offered = crate::extensions::cursor_shape_for_launch(h, &config, &s.launch);
    match s.client_cursor.on_request(payload, offered, p.cursor_owner) {
        Some(enabled) => {
            if enabled && let Some(injector) = p.injector.as_ref() {
                injector.note_client_cursor_enabled();
            }
            tracing::info!(
                client = %s.launch.client.name,
                enabled,
                state = s.client_cursor.state_session(),
                "client-drawn cursor"
            );
            s.wake_recovery();
            let _ = control_wake.send(&[1]);
        }
        None => tracing::debug!(
            len = payload.len(),
            offered,
            "invalid or unoffered cursor shape request"
        ),
    }
    true
}

/// Sends the device-drawn cursor's queued shape, position or state to `peer_id`.
pub(super) fn send_cursor_updates(
    control_wake: &Arc<UdpSocket>,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Arc<Session>,
) {
    // The device-drawn cursor's shapes (0x5541): reliable, the newest at
    // most every 16 ms.
    if s.client_cursor.queued() {
        let shape = s
            .client_cursor
            .take(p.cursor_owner, Instant::now(), |output| {
                let wake = control_wake.clone();
                p.cursor_scale.poll(
                    output,
                    butterpollo_win_display::display::output_scale,
                    move || {
                        let _ = wake.send(&[1]);
                    },
                )
            });
        if let Some(shape) = shape {
            send(host, peer_id, p, s, SHAPE, &shape, Delivery::Reliable);
        }
    }
    // Host cursor position sync (0x5542): unreliable, latest wins, sent only when the client
    // opted in with a v2 CursorShapeRequest.
    if s.client_cursor.pos_queued()
        && let Some(pos) = s.client_cursor.take_position(p.cursor_owner)
    {
        send(host, peer_id, p, s, POSITION, &pos, Delivery::Unreliable);
    }
    // Cursor state (0x5542 version 2) for automatic mouse mode: Windows' cursor and clip read
    // now, the capture's pointer as the frame path noted it. A change beyond the position goes
    // reliably as well, with the same seq, so it cannot be lost.
    if s.client_cursor.state_session() {
        if let Some(reading) = p.injector.as_mut().and_then(|i| i.os_cursor()) {
            s.client_cursor.note_os(
                p.cursor_owner,
                OsCursor::from_fractions(reading.showing, reading.position, reading.clip),
            );
        }
        if let Some((state, reliable)) = s.client_cursor.take_state(p.cursor_owner) {
            send(host, peer_id, p, s, POSITION, &state, Delivery::Unreliable);
            if reliable {
                send(host, peer_id, p, s, POSITION, &state, Delivery::Reliable);
            }
        }
    }
}

/// Sends one cursor message of `kind` on channel 0.
fn send(
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Session,
    kind: u16,
    payload: &[u8],
    delivery: Delivery,
) {
    let message = match p.encrypt(s, kind, payload) {
        Ok(message) => message,
        Err(e) => {
            tracing::warn!(kind, error = %format!("{e:#}"), "cursor message not encrypted");
            return;
        }
    };
    let packet = match delivery {
        Delivery::Reliable => PacketKind::Reliable,
        Delivery::Unreliable => PacketKind::AlwaysUnreliable { sequenced: false },
    };
    if let Err(e) = host
        .peer_mut(peer_id)
        .send(0, &Packet::new(message, packet))
    {
        // A lost unreliable copy is replaced by the next message.
        if delivery == Delivery::Reliable {
            tracing::warn!(kind, error = %e, "cursor message not sent");
        } else {
            tracing::debug!(kind, error = %e, "cursor message not sent");
        }
    }
}
