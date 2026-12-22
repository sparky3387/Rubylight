//! The DSU (cemuhook) motion server (`enable_dsu_server`, off by default):
//! emulators on the PC read each streamed controller's gyroscope,
//! accelerometer, buttons and touch from UDP `dsu_server_port` (26760). The
//! packets and the client registrations are `butterpollo_input_policy::dsu`'s; the
//! setting names and port are Foundation Sunshine's
//! (AlkaidLab/foundation-sunshine, GPL-3.0). Unlike its server this one
//! listens only on `127.0.0.1` unless `dsu_server_lan` asks for an emulator
//! on another network device.
//!
//! The control thread only updates a slot and wakes the sender; nothing is
//! sent from it, and with the setting off [`observe`] returns at once. The
//! client registrations have a lock of their own, so a flood of spoofed
//! requests cannot stall the input path.
use butterpollo_input_policy::{
    dsu::{self, Clients, Request, SLOTS, Slots},
    input::Input,
};
use butterpollo_session::session::Warnings;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Console warning code when the port cannot be opened.
pub const WARNING: &str = "dsu_server_port";
/// How long the receiver waits for a packet before it drops stale clients.
const RECEIVE_TIMEOUT: Duration = Duration::from_millis(500);

static SERVER: OnceLock<Arc<Server>> = OnceLock::new();

struct Server {
    socket: UdpSocket,
    /// Random, as every DSU server's: a client sees a restarted server as new.
    id: u32,
    started: Instant,
    /// The slots and their changes, the only state the input path takes.
    state: Mutex<State>,
    /// The clients that asked for pad data: never touched by [`observe`].
    clients: Mutex<Clients>,
    /// When each source IP last got Ports-info replies, so a spoofed source or
    /// varying source ports cannot reflection-amplify Ports requests or grow memory unboundedly.
    ports_replies: Mutex<PortsReplies>,
    /// Whether at least one emulator subscriber is registered; updated under `clients`.
    has_subscribers: AtomicBool,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    slots: Slots,
    /// Slots whose pad data changed since the sender last ran.
    dirty: [bool; SLOTS],
}

/// The address the server listens on: this PC only unless the user asks for
/// emulators on the network (`dsu_server_lan`).
fn bind_address(port: u16, lan: bool) -> SocketAddr {
    let ip = if lan {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    (ip, port).into()
}

/// Starts the server when `port` is set (`Config::dsu_server_port`). A port
/// that cannot be opened is a console warning; the stream works without it.
static RUNTIME_WARNING: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn runtime_warning() -> Option<String> {
    RUNTIME_WARNING.lock().unwrap().clone()
}

fn set_runtime_warning(message: Option<String>) {
    *RUNTIME_WARNING.lock().unwrap() = message;
}

pub fn start(port: Option<u16>, lan: bool, warnings: &Warnings) {
    set_runtime_warning(None);
    let Some(port) = port else { return };
    let address = bind_address(port, lan);
    let socket = match UdpSocket::bind(address) {
        Ok(socket) => socket,
        Err(error) => {
            tracing::warn!(port, %error, "DSU motion server unavailable");
            warnings.set(
                WARNING,
                format!(
                    "Emulators can't read controller motion: UDP port {port} could not be opened ({error}). Choose another DSU server port or close the program using it, then restart the host."
                ),
            );
            return;
        }
    };
    let receiver = socket.try_clone().and_then(|receiver| {
        receiver.set_read_timeout(Some(RECEIVE_TIMEOUT))?;
        Ok(receiver)
    });
    let local = socket.local_addr().map(|local| local.to_string());
    let receiver = match receiver {
        Ok(receiver) => receiver,
        Err(error) => {
            tracing::warn!(port, %error, "DSU motion server unavailable");
            warnings.set(WARNING, format!("Emulators can't read controller motion: the DSU server could not start ({error})."));
            return;
        }
    };
    warnings.clear(WARNING);
    let server = Arc::new(Server {
        socket,
        id: rand::random(),
        started: Instant::now(),
        state: Mutex::new(State::default()),
        clients: Mutex::new(Clients::default()),
        ports_replies: Mutex::new(PortsReplies::default()),
        has_subscribers: AtomicBool::new(false),
        wake: Condvar::new(),
    });
    if SERVER.set(server.clone()).is_err() {
        return;
    }
    tracing::info!(
        port,
        lan,
        address = local.as_deref().unwrap_or("unknown"),
        "DSU motion server listening"
    );
    let receiving = server.clone();
    let spawned = std::thread::Builder::new()
        .name("dsu-receive".into())
        .spawn(move || receiving.receive(&receiver))
        .and_then(|_| {
            std::thread::Builder::new()
                .name("dsu-send".into())
                .spawn(move || server.send())
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "DSU motion server threads could not start");
        warnings.set(
            WARNING,
            format!(
                "Emulators can't read controller motion: the DSU server could not start ({error})."
            ),
        );
    }
}

/// A streamed controller's input from `session`: updates its slot.
pub fn observe(session: &str, input: &Input) {
    let Some(server) = SERVER.get() else { return };
    server.observe_on(session, input);
}

/// A session ended: its controllers leave their slots.
pub fn forget(session: &str) {
    let Some(server) = SERVER.get() else { return };
    server.forget_on(session);
}

/// How often one source IP may get a batch of Ports-info replies.
const PORTS_REPLY_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum distinct source IPs tracked for Ports-info rate limiting.
const MAX_PORTS_REPLY_SOURCES: usize = 64;
const PORTS_REPLY_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct PortsReplies {
    seen: std::collections::HashMap<IpAddr, Instant>,
    last_prune: Option<Instant>,
}

/// Whether `from` may get Ports-info replies now; records the allowance when it may.
/// Keyed by canonical source IP with a hard capacity cap and throttled pruning to prevent
/// source-port rate-limit bypass, memory DoS, and per-packet O(N) scans.
fn ports_reply_allowed(state: &mut PortsReplies, from: SocketAddr, now: Instant) -> bool {
    let ip = from.ip().to_canonical();
    let should_prune = state.seen.len() >= MAX_PORTS_REPLY_SOURCES
        || state
            .last_prune
            .is_none_or(|t| now.saturating_duration_since(t) >= PORTS_REPLY_INTERVAL);
    if should_prune {
        state
            .seen
            .retain(|_, seen| now.saturating_duration_since(*seen) < PORTS_REPLY_TTL);
        state.last_prune = Some(now);
    }
    if state
        .seen
        .get(&ip)
        .is_some_and(|seen| now.saturating_duration_since(*seen) < PORTS_REPLY_INTERVAL)
    {
        return false;
    }
    if !state.seen.contains_key(&ip) && state.seen.len() >= MAX_PORTS_REPLY_SOURCES {
        return false;
    }
    state.seen.insert(ip, now);
    true
}

impl Server {
    fn observe_on(&self, session: &str, input: &Input) {
        if !matches!(
            input,
            Input::Controller { .. }
                | Input::Arrival { .. }
                | Input::ControllerTouch { .. }
                | Input::Motion { .. }
                | Input::Battery { .. }
        ) {
            return;
        }
        let now = self.started.elapsed().as_micros() as u64;
        let notify = {
            let mut state = self.state.lock().unwrap();
            let changed = state.slots.apply_mask(session, input, now);
            if changed != 0 && self.has_subscribers.load(Ordering::Acquire) {
                for (slot, dirty) in state.dirty.iter_mut().enumerate() {
                    if changed & (1 << slot) != 0 {
                        *dirty = true;
                    }
                }
                true
            } else {
                false
            }
        };
        if notify {
            self.wake.notify_one();
        }
    }

    fn forget_on(&self, session: &str) {
        let notify = {
            let mut state = self.state.lock().unwrap();
            let freed = state.slots.forget(session);
            if !freed.is_empty() && self.has_subscribers.load(Ordering::Acquire) {
                for slot in freed {
                    state.dirty[usize::from(slot)] = true;
                }
                true
            } else {
                false
            }
        };
        if notify {
            self.wake.notify_one();
        }
    }

    /// Answers requests and records subscriptions.
    fn receive(&self, socket: &UdpSocket) {
        self.receive_with_warnings(socket, None);
    }

    fn receive_with_warnings(&self, socket: &UdpSocket, warnings: Option<&Warnings>) {
        let mut buffer = [0u8; 1024];
        let mut oversized_warn = crate::network::Throttle::new();
        while self.receive_one(socket, &mut buffer, warnings, &mut oversized_warn) {}
    }

    fn receive_one(
        &self,
        socket: &UdpSocket,
        buffer: &mut [u8],
        warnings: Option<&Warnings>,
        oversized_warn: &mut crate::network::Throttle,
    ) -> bool {
        let (len, from) = match socket.recv_from(buffer) {
            Ok(received) => received,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                let mut clients = self.clients.lock().unwrap();
                clients.prune(Instant::now());
                self.has_subscribers
                    .store(!clients.is_empty(), Ordering::Release);
                return true;
            }
            // Windows reports an ICMP reset or oversized UDP datagram (`WSAEMSGSIZE`, 10040)
            // on receive; keep serving other requests instead of tearing down the DSU server.
            Err(error) if butterpollo_win_io::net::datagram_lost(&error) => {
                if error.raw_os_error() == Some(10040)
                    && let Some(skipped) = oversized_warn.allow()
                {
                    tracing::warn!(
                        %error,
                        skipped,
                        "DSU motion server dropped an oversized datagram"
                    );
                }
                return true;
            }
            Err(error) => {
                tracing::warn!(%error, "DSU motion server stopped receiving");
                let message = format!(
                    "Emulators can't read controller motion: the DSU server stopped ({error})."
                );
                if let Some(warnings) = warnings {
                    warnings.set(WARNING, message);
                } else {
                    set_runtime_warning(Some(message));
                }
                return false;
            }
        };
        let Some((_, request)) = dsu::parse(&buffer[..len]) else {
            return true;
        };
        match request {
            Request::Version => self.reply(&dsu::version_reply(self.id), from),
            Request::Ports { count, slots } => {
                // A ~28-byte request must not reflection-amplify to a batch of
                // replies at an unbounded rate: one batch per source a second is
                // far more than an emulator's query at connect.
                if !ports_reply_allowed(
                    &mut self.ports_replies.lock().unwrap(),
                    from,
                    Instant::now(),
                ) {
                    return true;
                }
                let replies: Vec<_> = {
                    let state = self.state.lock().unwrap();
                    slots[..usize::from(count)]
                        .iter()
                        .map(|&slot| dsu::port_info(self.id, slot, state.slots.pad(slot)))
                        .collect()
                };
                for reply in replies {
                    self.reply(&reply, from);
                }
            }
            Request::PadData { flags, slot, mac } => {
                // The clients have their own lock: registering never
                // delays [`observe`] on the control thread. Only lock `self.state`
                // and wake `dsu-send` when a *new* slot subscription was actually added
                // (never on keepalive refreshes or cap-rejected floods).
                let now = Instant::now();
                let newly_subscribed_mask = {
                    let mut clients = self.clients.lock().unwrap();
                    let target_mask: u8 = if flags == 0 {
                        0x0f
                    } else {
                        let mut m = 0u8;
                        if flags & 1 != 0 && usize::from(slot) < SLOTS {
                            m |= 1 << slot;
                        }
                        if flags & 2 != 0 {
                            for s in 0..SLOTS {
                                if dsu::mac(s as u8) == mac {
                                    m |= 1 << s;
                                }
                            }
                        }
                        m
                    };
                    let subscribed_mask = |clients: &mut Clients| -> u8 {
                        let mut mask = 0u8;
                        for s in 0..SLOTS {
                            if target_mask & (1 << s) != 0
                                && clients.subscribers(s as u8, now).contains(&from)
                            {
                                mask |= 1 << s;
                            }
                        }
                        mask
                    };
                    let before = subscribed_mask(&mut clients);
                    clients.register(from, flags, slot, mac, now);
                    self.has_subscribers
                        .store(!clients.is_empty(), Ordering::Release);
                    let after = subscribed_mask(&mut clients);
                    after & !before
                };
                if newly_subscribed_mask != 0 {
                    // A new subscriber gets the current state now, not at the
                    // controller's next change.
                    let notify = {
                        let mut state = self.state.lock().unwrap();
                        let mut any = false;
                        for slot in 0..SLOTS {
                            if newly_subscribed_mask & (1 << slot) != 0
                                && state.slots.pad(slot as u8).is_some()
                            {
                                state.dirty[slot] = true;
                                any = true;
                            }
                        }
                        any
                    };
                    if notify {
                        self.wake.notify_one();
                    }
                }
            }
        }
        true
    }

    /// Sends the slots that changed to the clients that want them. The
    /// changed slots are taken under the input path's lock and the clients
    /// are read after it is released: walking the client map never holds up
    /// a controller packet.
    fn send(&self) {
        let mut packets: Vec<(Vec<u8>, Vec<SocketAddr>)> = Vec::with_capacity(SLOTS);
        let mut state = self.state.lock().unwrap();
        loop {
            while !state.dirty.contains(&true) {
                state = self.wake.wait(state).unwrap();
            }
            let now = Instant::now();
            let mut changed: [Option<SlotSnapshot>; SLOTS] = std::array::from_fn(|_| None);
            for (slot, entry) in changed.iter_mut().enumerate() {
                if !std::mem::take(&mut state.dirty[slot]) {
                    continue;
                }
                let slot_u8 = slot as u8;
                *entry = Some(SlotSnapshot {
                    pad: state.slots.pad(slot_u8).cloned(),
                    number: state.slots.next_number(slot_u8),
                });
            }
            drop(state);
            self.collect_packets(&changed, now, &mut packets);
            for (packet, subscribers) in &packets {
                for to in subscribers {
                    self.reply(packet, *to);
                }
            }
            state = self.state.lock().unwrap();
        }
    }

    fn collect_packets(
        &self,
        changed: &[Option<SlotSnapshot>; SLOTS],
        now: Instant,
        packets: &mut Vec<(Vec<u8>, Vec<SocketAddr>)>,
    ) {
        collect_packets_with(
            self.id,
            &self.clients,
            &self.has_subscribers,
            changed,
            now,
            packets,
        );
    }

    fn reply(&self, packet: &[u8], to: SocketAddr) {
        if let Err(error) = self.socket.send_to(packet, to) {
            tracing::debug!(%error, %to, "DSU packet not sent");
        }
    }
}

struct SlotSnapshot {
    pad: Option<dsu::Pad>,
    number: u32,
}

fn collect_packets_with(
    server_id: u32,
    clients: &Mutex<Clients>,
    has_subscribers: &AtomicBool,
    changed: &[Option<SlotSnapshot>; SLOTS],
    now: Instant,
    packets: &mut Vec<(Vec<u8>, Vec<SocketAddr>)>,
) {
    packets.clear();
    if changed.iter().all(Option::is_none) {
        return;
    }
    let mut clients = clients.lock().unwrap();
    for (slot, entry) in changed.iter().enumerate() {
        let Some(snapshot) = entry else { continue };
        let slot_u8 = slot as u8;
        let subscribers = clients.subscribers(slot_u8, now);
        if !subscribers.is_empty() {
            let packet = match &snapshot.pad {
                Some(pad) => dsu::pad_data(server_id, slot_u8, pad, snapshot.number),
                None => dsu::pad_data_disconnected(server_id, slot_u8, snapshot.number),
            };
            packets.push((packet, subscribers));
        }
    }
    has_subscribers.store(!clients.is_empty(), Ordering::Release);
}

/// Encodes outgoing packets under the clients lock separately from the input
/// state lock; empty-slot changes never wait on subscriber matching.
#[cfg(test)]
fn build_packets(
    server_id: u32,
    clients: &Mutex<Clients>,
    changed: Vec<(u8, Option<dsu::Pad>, u32)>,
    now: Instant,
) -> Vec<(Vec<u8>, Vec<SocketAddr>)> {
    let mut array: [Option<SlotSnapshot>; SLOTS] = std::array::from_fn(|_| None);
    for (slot, pad, number) in changed {
        array[usize::from(slot)] = Some(SlotSnapshot { pad, number });
    }
    let has_subscribers = AtomicBool::new(true);
    let mut packets = Vec::new();
    collect_packets_with(
        server_id,
        clients,
        &has_subscribers,
        &array,
        now,
        &mut packets,
    );
    packets
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The motion server is a passwordless input feed: an emulator on this PC
    /// reaches it at 127.0.0.1, and only `dsu_server_lan` exposes it.
    #[test]
    fn the_motion_server_listens_on_loopback_unless_lan_access_is_on() {
        let local = bind_address(26760, false);
        assert!(local.ip().is_loopback());
        assert_eq!(local.port(), 26760);
        let lan = bind_address(26760, true);
        assert!(lan.ip().is_unspecified());
        assert_eq!(lan.port(), 26760);
    }

    #[test]
    fn disconnect_and_session_forget_emit_disconnected_neutral_pad_data() {
        let mut state = State::default();
        let clients = Mutex::new(Clients::default());
        let sub: SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let now = Instant::now();
        clients.lock().unwrap().register(sub, 0, 0, [0; 6], now);

        // Connect controller 0 with held A button and stick deflection.
        let slot = state
            .slots
            .apply(
                "s1",
                &Input::Controller {
                    id: 0,
                    active: 1,
                    buttons: dsu::button::A,
                    left_trigger: 200,
                    right_trigger: 100,
                    sticks: [20_000, -20_000, 0, 0],
                },
                100,
            )
            .unwrap();
        assert_eq!(slot, 0);

        // Disconnect controller via active = 0: must emit disconnected neutral MSG_PAD_DATA.
        let cleared = state
            .slots
            .apply(
                "s1",
                &Input::Controller {
                    id: 0,
                    active: 0,
                    buttons: 0,
                    left_trigger: 0,
                    right_trigger: 0,
                    sticks: [0; 4],
                },
                200,
            )
            .unwrap();
        assert_eq!(cleared, 0);
        let pad = state.slots.pad(0).cloned();
        assert!(pad.is_none());
        let packets = build_packets(
            42,
            &clients,
            vec![(0, pad, state.slots.next_number(0))],
            now,
        );
        assert_eq!(packets.len(), 1);
        let (pkt, recipients) = &packets[0];
        assert_eq!(recipients, &[sub]);
        assert_eq!(pkt.len(), 100);
        assert_eq!(pkt[21], 0, "slot state must be 0 (not connected)");
        assert_eq!(pkt[31], 0, "connected byte must be 0");
        assert_eq!(pkt[36..40], [0, 0, 0, 0], "buttons cleared");
        assert_eq!(pkt[40..44], [128, 128, 128, 128], "sticks centered");

        // Reconnect and end session via `forget`: also emits disconnected neutral MSG_PAD_DATA.
        state
            .slots
            .apply(
                "s2",
                &Input::Controller {
                    id: 0,
                    active: 1,
                    buttons: dsu::button::B,
                    left_trigger: 255,
                    right_trigger: 0,
                    sticks: [0; 4],
                },
                300,
            )
            .unwrap();
        let freed = state.slots.forget("s2");
        assert_eq!(freed, vec![0]);
        let packets = build_packets(
            42,
            &clients,
            vec![(0, state.slots.pad(0).cloned(), state.slots.next_number(0))],
            now,
        );
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0[21], 0);
        assert_eq!(packets[0].0[31], 0);
    }

    #[test]
    fn oversized_datagram_is_classified_as_datagram_lost_and_keeps_serving() {
        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server_sock.local_addr().unwrap();
        let client_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        client_sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        server_sock
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();

        let server = Arc::new(Server {
            socket: server_sock.try_clone().unwrap(),
            id: 99,
            started: Instant::now(),
            state: Mutex::default(),
            clients: Mutex::default(),
            ports_replies: Mutex::default(),
            has_subscribers: AtomicBool::new(false),
            wake: std::sync::Condvar::new(),
        });
        let warnings = Warnings::default();
        let mut buf = [0u8; 1024];
        let mut throttle = crate::network::Throttle::new();

        // 1. Send an oversized UDP payload (> 1024-byte recv buffer) to trigger WSAEMSGSIZE (10040) on Windows.
        let oversized = vec![0u8; 2048];
        client_sock.send_to(&oversized, addr).unwrap();
        assert!(
            server.receive_one(&server_sock, &mut buf, Some(&warnings), &mut throttle),
            "oversized datagram must not stop DSU server"
        );
        assert!(warnings.snapshot().is_empty());

        // 2. Immediately send a valid DSU version request (`DSUC`); the server must still be alive and answer (`DSUS`).
        let mut req = [0u8; 20];
        req[0..4].copy_from_slice(b"DSUC");
        req[4..6].copy_from_slice(&1001u16.to_le_bytes());
        req[6..8].copy_from_slice(&4u16.to_le_bytes());
        req[16..20].copy_from_slice(&dsu::MSG_VERSION.to_le_bytes());
        let crc = crc32(&req);
        req[8..12].copy_from_slice(&crc.to_le_bytes());
        client_sock.send_to(&req, addr).unwrap();
        assert!(server.receive_one(&server_sock, &mut buf, Some(&warnings), &mut throttle));

        let mut reply = [0u8; 64];
        let (len, _) = client_sock.recv_from(&mut reply).unwrap();
        assert!(len >= 20, "expected DSU version reply, got {len} bytes");
        assert_eq!(&reply[0..4], b"DSUS");

        // 3. Fatal receive error (`WSAEINVAL` on an unbound socket) must stop the loop and record the console warning.
        let raw = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .unwrap();
        let unbound: UdpSocket = raw.into();
        let fatal_warnings = Warnings::default();
        assert!(!server.receive_one(&unbound, &mut buf, Some(&fatal_warnings), &mut throttle));
        let snap = fatal_warnings.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].code, WARNING);
    }

    #[test]
    fn zero_subscriber_observe_skips_dirty_and_wake_until_subscriber_registers() {
        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server_sock.local_addr().unwrap();
        let client_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        server_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();

        let server = Arc::new(Server {
            socket: server_sock.try_clone().unwrap(),
            id: 77,
            started: Instant::now(),
            state: Mutex::default(),
            clients: Mutex::default(),
            ports_replies: Mutex::default(),
            has_subscribers: AtomicBool::new(false),
            wake: Condvar::new(),
        });

        let a_pressed = Input::Controller {
            id: 0,
            active: 1,
            buttons: dsu::button::A,
            left_trigger: 0,
            right_trigger: 0,
            sticks: [0; 4],
        };
        server.observe_on("s1", &a_pressed);
        assert!(!server.has_subscribers.load(Ordering::Acquire));
        {
            let state = server.state.lock().unwrap();
            assert_eq!(state.dirty, [false; SLOTS]);
            assert!(
                state.slots.pad(0).is_some(),
                "controller slot must still update for future Ports/PadData queries"
            );
        }

        // Disconnecting with zero subscribers also avoids dirtying/waking.
        server.forget_on("s1");
        assert_eq!(server.state.lock().unwrap().dirty, [false; SLOTS]);

        // Reconnect before a subscriber arrives, then send a valid PadData subscription.
        server.observe_on("s1", &a_pressed);
        let mut sub_req = [0u8; 28];
        sub_req[0..4].copy_from_slice(b"DSUC");
        sub_req[4..6].copy_from_slice(&1001u16.to_le_bytes());
        sub_req[6..8].copy_from_slice(&12u16.to_le_bytes());
        sub_req[16..20].copy_from_slice(&dsu::MSG_PAD_DATA.to_le_bytes());
        sub_req[20] = 1; // flags: slot-based registration
        sub_req[21] = 0; // slot 0
        let crc = crc32(&sub_req);
        sub_req[8..12].copy_from_slice(&crc.to_le_bytes());
        client_sock.send_to(&sub_req, addr).unwrap();

        let mut buf = [0u8; 1024];
        let mut throttle = crate::network::Throttle::new();
        assert!(server.receive_one(&server_sock, &mut buf, None, &mut throttle));
        assert!(server.has_subscribers.load(Ordering::Acquire));
        {
            let mut state = server.state.lock().unwrap();
            assert!(
                state.dirty[0],
                "new subscriber must see existing connected slot marked dirty"
            );
            state.dirty = [false; SLOTS];
        }

        // Subsequent observe with an active subscriber marks dirty normally.
        server.observe_on(
            "s1",
            &Input::Controller {
                id: 0,
                active: 1,
                buttons: dsu::button::B,
                left_trigger: 0,
                right_trigger: 0,
                sticks: [0; 4],
            },
        );
        assert!(server.state.lock().unwrap().dirty[0]);

        // Timed-out subscriber clears `has_subscribers` via `collect_packets_with`.
        let future = Instant::now() + dsu::CLIENT_TIMEOUT + Duration::from_secs(1);
        let changed: [Option<SlotSnapshot>; SLOTS] = std::array::from_fn(|i| {
            (i == 0).then_some(SlotSnapshot {
                pad: None,
                number: 1,
            })
        });
        let mut packets = Vec::new();
        collect_packets_with(
            server.id,
            &server.clients,
            &server.has_subscribers,
            &changed,
            future,
            &mut packets,
        );
        assert!(packets.is_empty());
        assert!(!server.has_subscribers.load(Ordering::Acquire));

        // Receive-timeout prune also clears stale `has_subscribers`.
        server.has_subscribers.store(true, Ordering::Release);
        assert!(server.receive_one(&server_sock, &mut buf, None, &mut throttle));
        assert!(!server.has_subscribers.load(Ordering::Acquire));
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }
}

#[cfg(test)]
mod ports_reply_tests {
    use super::{Instant, MAX_PORTS_REPLY_SOURCES, PortsReplies, SocketAddr, ports_reply_allowed};
    use std::time::Duration;

    #[test]
    fn one_source_gets_one_ports_batch_a_second() {
        let mut at = PortsReplies::default();
        let from: SocketAddr = "192.0.2.10:12345".parse().unwrap();
        let same_ip_other_port: SocketAddr = "192.0.2.10:54321".parse().unwrap();
        let other: SocketAddr = "192.0.2.11:12345".parse().unwrap();
        let now = Instant::now();
        assert!(ports_reply_allowed(&mut at, from, now));
        assert!(
            !ports_reply_allowed(&mut at, from, now),
            "a second batch at once is refused"
        );
        assert!(
            !ports_reply_allowed(&mut at, same_ip_other_port, now),
            "varying source ports on the same IP cannot bypass the limit"
        );
        assert!(
            ports_reply_allowed(&mut at, other, now),
            "another source is unaffected"
        );
        assert!(
            ports_reply_allowed(&mut at, from, now + Duration::from_secs(2)),
            "the same source may ask again later"
        );

        // Hard capacity cap bounds memory under spoofed-IP floods.
        let mut capped = PortsReplies::default();
        for i in 0..MAX_PORTS_REPLY_SOURCES {
            let addr: SocketAddr = format!("192.0.2.{}:1000", (i % 250) + 1).parse().unwrap();
            assert!(ports_reply_allowed(&mut capped, addr, now));
        }
        let overflow: SocketAddr = "198.51.100.99:1000".parse().unwrap();
        assert!(!ports_reply_allowed(&mut capped, overflow, now));
    }
}
