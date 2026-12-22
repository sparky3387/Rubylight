//! Direct-UDP input fast path on the host: AES-128-GCM key derivation, authentication,
//! decryption, and anti-replay state for [`rubylight_protocol::direct_input`].
//!
//! Each connected control peer registers its launch `rikey` and ENet peer address in
//! [`DirectInputTable`]. When a datagram starting with [`MAGIC`] arrives on the control UDP
//! socket, the socket resolves the sender through roaming (`peer_of`), authenticates and
//! decrypts it in-place, and hands the plaintext `NV_INPUT_*` payload straight to the
//! control loop's input handler without touching ENet.

use butterpollo_crypto::crypto::{PacketSealer, ecb_block, gcm_seal_aad};
use rubylight_protocol::direct_input::{
    DatagramRef, Header, KEY_BLOCK, MAX_DATAGRAM_BYTES, MAX_PAYLOAD_BYTES, ReplayGuard,
    SESSION_TAG_BYTES, TAG_BLOCK, write_datagram,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use rubylight_protocol::direct_input::{
    FLAG_ADDITIVE, MAGIC, SDP_ATTRIBUTE, StreamKey, is_direct_input,
};

/// How long a reliable ENet neutral-axis, gyro-park, or touch-release transition fences out
/// older in-flight direct-UDP packets for that specific logical sub-stream.
pub const RELIABLE_FENCE: Duration = Duration::from_millis(20);

/// Summary of a reliable ENet `0x0206` input event used to fence out stale in-flight
/// direct-UDP packets for the same logical stream without changing the wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReliableInput {
    Controller {
        controller: u8,
        active_mask: u16,
        buttons: u32,
        /// Bitmask of axes currently at neutral (bit 0: LT, 1: RT, 2: LS, 3: RS).
        zero_axes: u8,
    },
    ControllerArrival {
        controller: u8,
    },
    GyroPark {
        controller: u8,
    },
    ControllerTouchDown {
        controller: u8,
        bucket: u8,
    },
    ControllerTouchEnd {
        controller: u8,
        bucket: u8,
    },
    ControllerTouchCancelAll {
        controller: u8,
    },
}

#[derive(Default)]
struct StreamFences {
    /// Last reliable `(active_mask, buttons)` per controller slot. Any direct-UDP controller
    /// update whose mask or buttons disagree came from before the latest ENet transition.
    controller_state: [Option<(u16, u32)>; 16],
    /// Bitmask of axes (`lt=0, rt=1, ls=2, rs=3`) last seen non-zero for each controller slot,
    /// so only axes that actually transitioned non-zero -> zero on reliable ENet get fenced.
    controller_nonzero_axes: [u8; 16],
    /// Independent fences per axis (`lt=0, rt=1, ls=2, rs=3`) after returning to neutral via
    /// reliable ENet, so subsequent unrelated button or axis transitions cannot wipe an active fence.
    controller_zero_fence: [[Option<Instant>; 4]; 16],
    /// Brief fence after a reliable ENet gyro park `(0, 0, 0)` per controller slot.
    gyro_park_until: [Option<Instant>; 16],
    /// Brief fence after a reliable ENet touch UP/CANCEL/HOVER_LEAVE per `(controller, bucket)`.
    touch_end_until: [[Option<Instant>; 4]; 16],
}

fn controller_payload_nonzero_axes(payload: &[u8]) -> u8 {
    let lt = payload[18];
    let rt = payload[19];
    let ls = u32::from_le_bytes([payload[20], payload[21], payload[22], payload[23]]);
    let rs = u32::from_le_bytes([payload[24], payload[25], payload[26], payload[27]]);
    u8::from(lt != 0)
        | (u8::from(rt != 0) << 1)
        | (u8::from(ls != 0) << 2)
        | (u8::from(rs != 0) << 3)
}

impl StreamFences {
    fn note(&mut self, input: ReliableInput, now: Instant) {
        match input {
            ReliableInput::Controller {
                controller,
                active_mask,
                buttons,
                zero_axes,
            } if usize::from(controller) < 16 => {
                let slot = usize::from(controller);
                let prev_nonzero = self.controller_nonzero_axes[slot];
                let dropped_axes = prev_nonzero & zero_axes;
                self.controller_state[slot] = Some((active_mask, buttons));
                self.controller_nonzero_axes[slot] = !zero_axes & 0x0F;
                let until = now + RELIABLE_FENCE;
                for (axis, fence) in self.controller_zero_fence[slot].iter_mut().enumerate() {
                    let bit = 1u8 << axis;
                    if dropped_axes & bit != 0 {
                        *fence = Some(fence.map_or(until, |prev| prev.max(until)));
                    } else if zero_axes & bit == 0 {
                        // Newer reliable ENet state explicitly moved this axis away from neutral.
                        *fence = None;
                    }
                }
            }
            ReliableInput::ControllerArrival { controller } if usize::from(controller) < 16 => {
                let slot = usize::from(controller);
                self.controller_state[slot] = None;
                self.controller_nonzero_axes[slot] = 0;
                self.controller_zero_fence[slot] = [None; 4];
                self.gyro_park_until[slot] = None;
                self.touch_end_until[slot] = [None; 4];
            }
            ReliableInput::GyroPark { controller } if usize::from(controller) < 16 => {
                self.gyro_park_until[usize::from(controller)] = Some(now + RELIABLE_FENCE);
            }
            ReliableInput::ControllerTouchDown { controller, bucket }
                if usize::from(controller) < 16 && usize::from(bucket) < 4 =>
            {
                self.touch_end_until[usize::from(controller)][usize::from(bucket)] = None;
            }
            ReliableInput::ControllerTouchEnd { controller, bucket }
                if usize::from(controller) < 16 && usize::from(bucket) < 4 =>
            {
                self.touch_end_until[usize::from(controller)][usize::from(bucket)] =
                    Some(now + RELIABLE_FENCE);
            }
            ReliableInput::ControllerTouchCancelAll { controller }
                if usize::from(controller) < 16 =>
            {
                self.touch_end_until[usize::from(controller)] = [Some(now + RELIABLE_FENCE); 4];
            }
            _ => {}
        }
    }

    fn allows(&self, key: StreamKey, payload: &[u8], now: Instant) -> bool {
        match key {
            StreamKey::Controller(controller) if usize::from(controller) < 16 => {
                if payload.len() < 34 {
                    return false;
                }
                let slot = usize::from(controller);
                let active = u16::from_le_bytes([payload[12], payload[13]]);
                let buttons = u32::from(u16::from_le_bytes([payload[16], payload[17]]))
                    | (u32::from(u16::from_le_bytes([payload[30], payload[31]])) << 16);
                if let Some((exp_active, exp_buttons)) = self.controller_state[slot]
                    && (active != exp_active || buttons != exp_buttons)
                {
                    return false;
                }
                let nonzero = controller_payload_nonzero_axes(payload);
                for axis in 0..4 {
                    if nonzero & (1 << axis) != 0
                        && self.controller_zero_fence[slot][axis].is_some_and(|until| now < until)
                    {
                        return false;
                    }
                }
                true
            }
            StreamKey::ControllerMotion {
                controller,
                motion_type: 2,
            } if usize::from(controller) < 16 => {
                !self.gyro_park_until[usize::from(controller)].is_some_and(|until| now < until)
            }
            StreamKey::ControllerTouch { controller, bucket }
                if usize::from(controller) < 16 && usize::from(bucket) < 4 =>
            {
                !self.touch_end_until[usize::from(controller)][usize::from(bucket)]
                    .is_some_and(|until| now < until)
            }
            _ => true,
        }
    }
}

/// Keys derived from one launch's `rikey` for direct-UDP input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectInputKeys {
    /// `AES-128-ECB(rikey, KEY_BLOCK)`: AES-128-GCM key.
    pub key: [u8; 16],
    /// `AES-128-ECB(rikey, TAG_BLOCK)[0..8]`: O(1) session lookup tag.
    pub session_tag: [u8; SESSION_TAG_BYTES],
}

impl DirectInputKeys {
    pub fn derive(rikey: &[u8; 16]) -> Self {
        let mut session_tag = [0; SESSION_TAG_BYTES];
        session_tag.copy_from_slice(&ecb_block(rikey, TAG_BLOCK)[..SESSION_TAG_BYTES]);
        Self {
            key: ecb_block(rikey, KEY_BLOCK),
            session_tag,
        }
    }
}

/// Seals `plaintext` into a direct-UDP wire datagram in `out`. Returns the total wire length,
/// or `None` if `plaintext` is empty or exceeds [`MAX_PAYLOAD_BYTES`].
pub fn seal_into(
    key: &[u8; 16],
    header: Header,
    plaintext: &[u8],
    out: &mut [u8; MAX_DATAGRAM_BYTES],
) -> Option<usize> {
    if plaintext.is_empty() || plaintext.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let mut ciphertext = [0u8; MAX_PAYLOAD_BYTES];
    let len = plaintext.len();
    ciphertext[..len].copy_from_slice(plaintext);
    let gcm_tag = gcm_seal_aad(key, &header.nonce(), &header.aad(), &mut ciphertext[..len]);
    write_datagram(&header, &gcm_tag, &ciphertext[..len], out)
}

type DirectInputReplayMap = HashMap<(String, [u8; 16]), Arc<Mutex<ReplayGuard>>>;

/// Direct-UDP input replay windows per `(launch.id, launch.key)`, kept across ENet control
/// disconnects, reconnects, and control-worker restarts so a live launch never discards its
/// anti-replay state under the same `rikey`, while distinct launches starting with an
/// identical key begin cleanly.
#[derive(Clone, Default)]
pub struct DirectInputReplayMemory(Arc<Mutex<DirectInputReplayMap>>);

impl DirectInputReplayMemory {
    pub fn for_launch(&self, id: &str, key: [u8; 16]) -> Arc<Mutex<ReplayGuard>> {
        Arc::clone(
            self.0
                .lock()
                .unwrap()
                .entry((id.to_owned(), key))
                .or_insert_with(|| Arc::new(Mutex::new(ReplayGuard::default()))),
        )
    }

    pub fn retain_launches<'a>(&self, live: impl IntoIterator<Item = (&'a str, &'a [u8; 16])>) {
        let keys: Vec<(&str, [u8; 16])> = live.into_iter().map(|(id, key)| (id, *key)).collect();
        self.0
            .lock()
            .unwrap()
            .retain(|(id, key), _| keys.iter().any(|(k_id, k_key)| k_id == id && k_key == key));
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}

/// Authenticated direct-UDP input table for one control socket, parameterized by peer handle `P`.
pub struct DirectInputTable<P> {
    entries: Vec<Entry<P>>,
}

impl<P> Default for DirectInputTable<P> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

struct Entry<P> {
    peer_id: P,
    peer_addr: SocketAddr,
    keys: DirectInputKeys,
    sealer: PacketSealer,
    replay: Arc<Mutex<ReplayGuard>>,
    fences: StreamFences,
}

impl<P: Copy + Eq> DirectInputTable<P> {
    /// Registers or replaces a peer's direct-UDP input credentials.
    pub fn insert(&mut self, peer_id: P, rikey: &[u8; 16], peer_addr: SocketAddr) {
        let keys = DirectInputKeys::derive(rikey);
        if let Some(existing) = self.entries.iter_mut().find(|e| e.peer_id == peer_id) {
            existing.peer_addr = peer_addr;
            if existing.keys != keys {
                existing.keys = keys;
                existing.sealer = PacketSealer::new(&keys.key);
                existing.replay = Arc::new(Mutex::new(ReplayGuard::default()));
                existing.fences = StreamFences::default();
            }
            return;
        }
        let sealer = PacketSealer::new(&keys.key);
        self.entries.push(Entry {
            peer_id,
            peer_addr,
            keys,
            sealer,
            replay: Arc::new(Mutex::new(ReplayGuard::default())),
            fences: StreamFences::default(),
        });
    }

    /// Registers or replaces a peer's direct-UDP input credentials backed by a persistent
    /// per-launch [`ReplayGuard`] from [`DirectInputReplayMemory::for_launch`].
    pub fn insert_with_replay(
        &mut self,
        peer_id: P,
        rikey: &[u8; 16],
        peer_addr: SocketAddr,
        replay: Arc<Mutex<ReplayGuard>>,
    ) {
        let keys = DirectInputKeys::derive(rikey);
        if let Some(existing) = self.entries.iter_mut().find(|e| e.peer_id == peer_id) {
            existing.peer_addr = peer_addr;
            if existing.keys != keys || !Arc::ptr_eq(&existing.replay, &replay) {
                existing.keys = keys;
                existing.sealer = PacketSealer::new(&keys.key);
                existing.replay = replay;
                existing.fences = StreamFences::default();
            }
            return;
        }
        let sealer = PacketSealer::new(&keys.key);
        self.entries.push(Entry {
            peer_id,
            peer_addr,
            keys,
            sealer,
            replay,
            fences: StreamFences::default(),
        });
    }

    /// Immediately evicts `peer_id` so a reused ENet peer slot can never receive stale
    /// direct-UDP datagrams from a previously connected peer.
    pub fn remove(&mut self, peer_id: P) {
        self.entries.retain(|e| e.peer_id != peer_id);
    }

    /// Records a reliable ENet `0x0206` transition for `peer_id` so delayed direct-UDP datagrams
    /// from before the transition cannot re-assert released buttons, sticks, gyro, or touches.
    pub fn note_reliable_input(&mut self, peer_id: P, input: ReliableInput, now: Instant) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.peer_id == peer_id) {
            entry.fences.note(input, now);
        }
    }

    /// Keeps only peers for which `keep` returns `true`.
    pub fn retain(&mut self, mut keep: impl FnMut(P) -> bool) {
        self.entries.retain(|e| keep(e.peer_id));
    }

    /// True if at least one peer is registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Parses, authenticates, replay-checks, and decrypts `datagram` from `peer_addr` into `out`.
    /// Returns `Some((peer_id, plaintext_len))` on success, or `None` to silently drop.
    pub fn open_into(
        &mut self,
        peer_addr: SocketAddr,
        datagram: &[u8],
        out: &mut [u8; MAX_PAYLOAD_BYTES],
    ) -> Option<(P, usize)> {
        self.open_into_at(peer_addr, datagram, out, Instant::now())
    }

    /// Deterministic variant of [`Self::open_into`] accepting the current timestamp `now`.
    pub fn open_into_at(
        &mut self,
        peer_addr: SocketAddr,
        datagram: &[u8],
        out: &mut [u8; MAX_PAYLOAD_BYTES],
        now: Instant,
    ) -> Option<(P, usize)> {
        let parsed = DatagramRef::parse(datagram).ok()?;
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.keys.session_tag == parsed.header.session_tag)?;
        if entry.peer_addr != peer_addr {
            return None;
        }
        let seq = parsed.header.seq;
        let mut replay = entry.replay.lock().unwrap();
        if !replay.check_window(seq) {
            return None;
        }
        let len = parsed.ciphertext.len();
        out[..len].copy_from_slice(parsed.ciphertext);
        if !entry.sealer.open_aad(
            &parsed.header.nonce(),
            &parsed.header.aad(),
            &parsed.gcm_tag,
            &mut out[..len],
        ) {
            return None;
        }
        let additive = parsed.header.is_additive();
        if additive {
            if !replay.accept_for(seq, true, StreamKey::Other) {
                return None;
            }
            return Some((entry.peer_id, len));
        }
        let key = StreamKey::from_payload(&out[..len]);
        if !replay.check_superseding(seq, key) {
            return None;
        }
        if !entry.fences.allows(key, &out[..len], now) {
            // Mark the authenticated seq seen so it cannot be replayed after the fence expires.
            replay.mark_seen(seq);
            return None;
        }
        if !replay.accept_for(seq, false, key) {
            return None;
        }
        drop(replay);
        if let StreamKey::Controller(controller) = key
            && usize::from(controller) < 16
            && len >= 34
        {
            entry.fences.controller_nonzero_axes[usize::from(controller)] =
                controller_payload_nonzero_axes(&out[..len]);
        }
        Some((entry.peer_id, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    const RIKEY: [u8; 16] = [
        0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED, 0xFE,
        0x0F,
    ];

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    }

    #[test]
    fn seal_open_rejects_wrong_peer_tamper_and_replay() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let mut table = DirectInputTable::default();
        table.insert(7usize, &RIKEY, addr(50000));

        let payload = b"\x00\x00\x00\x07\x00\x00\x00\x07\x00\x01\xFF\xFF";
        let mut wire = [0u8; MAX_DATAGRAM_BYTES];
        let wire_len = seal_into(
            &keys.key,
            Header {
                flags: FLAG_ADDITIVE,
                session_tag: keys.session_tag,
                seq: 1,
            },
            payload,
            &mut wire,
        )
        .unwrap();

        let mut plain = [0u8; MAX_PAYLOAD_BYTES];
        // Wrong source address rejected before replay advances
        assert!(
            table
                .open_into(addr(50001), &wire[..wire_len], &mut plain)
                .is_none()
        );
        // Tampered ciphertext rejected before replay advances
        let mut tampered = wire;
        tampered[wire_len - 1] ^= 0x01;
        assert!(
            table
                .open_into(addr(50000), &tampered[..wire_len], &mut plain)
                .is_none()
        );
        // Authentic packet succeeds
        let (peer_id, len) = table
            .open_into(addr(50000), &wire[..wire_len], &mut plain)
            .unwrap();
        assert_eq!(peer_id, 7);
        assert_eq!(&plain[..len], payload);
        // Replay rejected
        assert!(
            table
                .open_into(addr(50000), &wire[..wire_len], &mut plain)
                .is_none()
        );
    }

    #[test]
    fn superseding_packets_reject_out_of_order_stale_state() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let mut table = DirectInputTable::default();
        table.insert(1usize, &RIKEY, addr(50000));

        let mut wire1 = [0u8; MAX_DATAGRAM_BYTES];
        let len1 = seal_into(
            &keys.key,
            Header {
                flags: 0,
                session_tag: keys.session_tag,
                seq: 5,
            },
            b"old",
            &mut wire1,
        )
        .unwrap();
        let mut wire2 = [0u8; MAX_DATAGRAM_BYTES];
        let len2 = seal_into(
            &keys.key,
            Header {
                flags: 0,
                session_tag: keys.session_tag,
                seq: 6,
            },
            b"new",
            &mut wire2,
        )
        .unwrap();

        let mut plain = [0u8; MAX_PAYLOAD_BYTES];
        // Newer arrives first
        let (_, len) = table
            .open_into(addr(50000), &wire2[..len2], &mut plain)
            .unwrap();
        assert_eq!(&plain[..len], b"new");
        // Older superseding packet is dropped
        assert!(
            table
                .open_into(addr(50000), &wire1[..len1], &mut plain)
                .is_none()
        );
    }

    fn controller_payload(
        controller: u16,
        active_mask: u16,
        buttons: u32,
        lt: u8,
        rt: u8,
        ls: (i16, i16),
        rs: (i16, i16),
    ) -> [u8; 34] {
        let mut p = [0u8; 34];
        p[0..4].copy_from_slice(&30u32.to_be_bytes());
        p[4..8].copy_from_slice(&12u32.to_le_bytes());
        p[8..10].copy_from_slice(&0x001Au16.to_le_bytes());
        p[10..12].copy_from_slice(&controller.to_le_bytes());
        p[12..14].copy_from_slice(&active_mask.to_le_bytes());
        p[14..16].copy_from_slice(&0x0014u16.to_le_bytes());
        p[16..18].copy_from_slice(&(buttons as u16).to_le_bytes());
        p[18] = lt;
        p[19] = rt;
        p[20..22].copy_from_slice(&ls.0.to_le_bytes());
        p[22..24].copy_from_slice(&ls.1.to_le_bytes());
        p[24..26].copy_from_slice(&rs.0.to_le_bytes());
        p[26..28].copy_from_slice(&rs.1.to_le_bytes());
        p[28..30].copy_from_slice(&0x009Cu16.to_le_bytes());
        p[30..32].copy_from_slice(&((buttons >> 16) as u16).to_le_bytes());
        p[32..34].copy_from_slice(&0x0055u16.to_le_bytes());
        p
    }

    fn gyro_payload(controller: u8, x: f32, y: f32, z: f32) -> [u8; 24] {
        let mut p = [0u8; 24];
        p[0..4].copy_from_slice(&20u32.to_be_bytes());
        p[4..8].copy_from_slice(&0x5500_0006u32.to_le_bytes());
        p[8] = controller;
        p[9] = 2; // GYRO
        p[12..16].copy_from_slice(&x.to_le_bytes());
        p[16..20].copy_from_slice(&y.to_le_bytes());
        p[20..24].copy_from_slice(&z.to_le_bytes());
        p
    }

    fn touch_payload(controller: u8, event: u8, touchpad: u8, pointer_id: u32) -> [u8; 28] {
        let mut p = [0u8; 28];
        p[0..4].copy_from_slice(&24u32.to_be_bytes());
        p[4..8].copy_from_slice(&0x5500_0005u32.to_le_bytes());
        p[8] = controller;
        p[9] = event;
        p[11] = touchpad;
        p[12..16].copy_from_slice(&pointer_id.to_le_bytes());
        p
    }

    fn seal(keys: &DirectInputKeys, seq: u32, payload: &[u8]) -> ([u8; MAX_DATAGRAM_BYTES], usize) {
        let mut wire = [0u8; MAX_DATAGRAM_BYTES];
        let len = seal_into(
            &keys.key,
            Header {
                flags: 0,
                session_tag: keys.session_tag,
                seq,
            },
            payload,
            &mut wire,
        )
        .unwrap();
        (wire, len)
    }

    #[test]
    fn remove_evicts_peer_and_per_stream_streams_do_not_drop_each_other() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let mut table = DirectInputTable::default();
        table.insert(7usize, &RIKEY, addr(50000));

        let (gyro, gyro_len) = seal(&keys, 10, &gyro_payload(0, 1.0, 2.0, 3.0));
        let (p1, p1_len) = seal(
            &keys,
            9,
            &controller_payload(0, 3, 0, 0, 0, (10000, 0), (0, 0)),
        );
        let (p2, p2_len) = seal(
            &keys,
            8,
            &controller_payload(1, 3, 0, 0, 0, (0, 12000), (0, 0)),
        );
        let mut plain = [0u8; MAX_PAYLOAD_BYTES];
        // Newer gyro arriving first must not drop slightly delayed P1 or P2 stick updates.
        assert!(
            table
                .open_into(addr(50000), &gyro[..gyro_len], &mut plain)
                .is_some()
        );
        assert!(
            table
                .open_into(addr(50000), &p1[..p1_len], &mut plain)
                .is_some()
        );
        assert!(
            table
                .open_into(addr(50000), &p2[..p2_len], &mut plain)
                .is_some()
        );

        // Evicting peer 7 immediately rejects subsequent packets from that peer.
        table.remove(7usize);
        let (next, next_len) = seal(&keys, 11, &gyro_payload(0, 4.0, 5.0, 6.0));
        assert!(
            table
                .open_into(addr(50000), &next[..next_len], &mut plain)
                .is_none()
        );
    }

    #[test]
    fn reliable_fences_prevent_cross_channel_stuck_inputs() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let mut table = DirectInputTable::default();
        table.insert(1usize, &RIKEY, addr(50000));
        let t0 = Instant::now();
        let mut plain = [0u8; MAX_PAYLOAD_BYTES];

        // 1. Button press on ENet with idle sticks (zero_axes = 0x0F, matching
        //    reliable_direct_input_notice) rejects delayed pre-press RLIN immediately, while
        //    post-press stick deflection 1 ms later succeeds with zero dead-zone.
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0x1000,
                zero_axes: 0x0F,
            },
            t0,
        );
        let (stale_btn, stale_len) = seal(
            &keys,
            10,
            &controller_payload(0, 1, 0, 0, 0, (12000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(addr(50000), &stale_btn[..stale_len], &mut plain, t0)
                .is_none()
        );
        let (fresh_btn, fresh_len) = seal(
            &keys,
            11,
            &controller_payload(0, 1, 0x1000, 0, 0, (14000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &fresh_btn[..fresh_len],
                    &mut plain,
                    t0 + Duration::from_millis(1),
                )
                .is_some()
        );

        // 2. Neutral left-stick return on ENet (zero_axes = 0x0F, as reliable_direct_input_notice
        //    reports when all axes are now 0) fences ONLY the previously non-zero left stick for
        //    RELIABLE_FENCE, while allowing fresh right-stick deflection immediately, and the
        //    fenced packet cannot be replayed after expiry.
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0x1000,
                zero_axes: 0x0F, // all axes zero now; only left stick transitioned non-zero -> zero
            },
            t0,
        );
        let (delayed_ls, delayed_ls_len) = seal(
            &keys,
            12,
            &controller_payload(0, 1, 0x1000, 0, 0, (9000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &delayed_ls[..delayed_ls_len],
                    &mut plain,
                    t0 + Duration::from_millis(5),
                )
                .is_none()
        );
        // Right-stick-only update passes immediately during the left-stick fence.
        let (rs_only, rs_len) = seal(
            &keys,
            13,
            &controller_payload(0, 1, 0x1000, 0, 0, (0, 0), (8000, -4000)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &rs_only[..rs_len],
                    &mut plain,
                    t0 + Duration::from_millis(5),
                )
                .is_some()
        );
        // Replaying the fenced seq 12 after fence expiry is still blocked by the replay window.
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &delayed_ls[..delayed_ls_len],
                    &mut plain,
                    t0 + RELIABLE_FENCE + Duration::from_millis(5),
                )
                .is_none()
        );
        // Fresh left-stick deflection after fence expiry succeeds.
        let (new_ls, new_ls_len) = seal(
            &keys,
            14,
            &controller_payload(0, 1, 0x1000, 0, 0, (5000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &new_ls[..new_ls_len],
                    &mut plain,
                    t0 + RELIABLE_FENCE + Duration::from_millis(5),
                )
                .is_some()
        );

        // 3. Gyro park fences delayed non-zero gyro for RELIABLE_FENCE.
        table.note_reliable_input(1usize, ReliableInput::GyroPark { controller: 0 }, t0);
        let (stale_gyro, stale_gyro_len) = seal(&keys, 15, &gyro_payload(0, 5.0, 0.0, 0.0));
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &stale_gyro[..stale_gyro_len],
                    &mut plain,
                    t0 + Duration::from_millis(5),
                )
                .is_none()
        );
        let (fresh_gyro, fresh_gyro_len) = seal(&keys, 16, &gyro_payload(0, 1.0, 0.0, 0.0));
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &fresh_gyro[..fresh_gyro_len],
                    &mut plain,
                    t0 + RELIABLE_FENCE + Duration::from_millis(1),
                )
                .is_some()
        );

        // 4. Touch UP fences delayed MOVE; a fresh touch DOWN clears the fence immediately.
        let bucket = StreamKey::touch_bucket(0, 1);
        table.note_reliable_input(
            1usize,
            ReliableInput::ControllerTouchEnd {
                controller: 0,
                bucket,
            },
            t0,
        );
        let (stale_move, stale_move_len) = seal(&keys, 17, &touch_payload(0, 3, 0, 1));
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &stale_move[..stale_move_len],
                    &mut plain,
                    t0 + Duration::from_millis(5),
                )
                .is_none()
        );
        table.note_reliable_input(
            1usize,
            ReliableInput::ControllerTouchDown {
                controller: 0,
                bucket,
            },
            t0 + Duration::from_millis(6),
        );
        let (fresh_move, fresh_move_len) = seal(&keys, 18, &touch_payload(0, 3, 0, 1));
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &fresh_move[..fresh_move_len],
                    &mut plain,
                    t0 + Duration::from_millis(6),
                )
                .is_some()
        );
    }

    #[test]
    fn unrelated_button_or_other_axis_does_not_wipe_active_zero_axis_fence() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let mut table = DirectInputTable::default();
        table.insert(1usize, &RIKEY, addr(50000));
        let t0 = Instant::now();
        let mut plain = [0u8; MAX_PAYLOAD_BYTES];

        // Start with both left and right sticks deflected via direct UDP.
        let (both_deflected, both_len) = seal(
            &keys,
            1,
            &controller_payload(0, 1, 0, 0, 0, (12000, 0), (9000, 0)),
        );
        assert!(
            table
                .open_into_at(addr(50000), &both_deflected[..both_len], &mut plain, t0)
                .is_some()
        );

        // 1. Reliable ENet returns left stick (bit 2) to neutral while right stick (bit 3) stays deflected.
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0,
                zero_axes: 0b0111,
            },
            t0 + Duration::from_millis(1),
        );

        // 2. 2 ms later, reliable ENet releases the right stick (bit 3) too; LS fence must remain intact!
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0,
                zero_axes: 0b1111,
            },
            t0 + Duration::from_millis(3),
        );

        // Delayed pre-release left-stick packet at t0 + 5 ms must still be fenced out.
        let (stale_ls, stale_ls_len) = seal(
            &keys,
            2,
            &controller_payload(0, 1, 0, 0, 0, (11000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &stale_ls[..stale_ls_len],
                    &mut plain,
                    t0 + Duration::from_millis(5),
                )
                .is_none(),
            "releasing RS must not wipe active LS neutral fence"
        );

        // 3. Unrelated button press with all axes still zero must NOT wipe either fence.
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0x1000,
                zero_axes: 0b1111,
            },
            t0 + Duration::from_millis(6),
        );
        let (stale_ls_btn, stale_ls_btn_len) = seal(
            &keys,
            3,
            &controller_payload(0, 1, 0x1000, 0, 0, (11000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &stale_ls_btn[..stale_ls_btn_len],
                    &mut plain,
                    t0 + Duration::from_millis(7),
                )
                .is_none(),
            "button press must not wipe active LS neutral fence"
        );

        // 4. Newer reliable ENet state where LS itself becomes non-zero clears only the LS fence
        //    while leaving the RS fence intact.
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0x1000,
                zero_axes: 0b1011,
            },
            t0 + Duration::from_millis(8),
        );
        let (fresh_ls, fresh_ls_len) = seal(
            &keys,
            4,
            &controller_payload(0, 1, 0x1000, 0, 0, (7000, 0), (0, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &fresh_ls[..fresh_ls_len],
                    &mut plain,
                    t0 + Duration::from_millis(8),
                )
                .is_some()
        );
        let (stale_rs, stale_rs_len) = seal(
            &keys,
            5,
            &controller_payload(0, 1, 0x1000, 0, 0, (7000, 0), (6000, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &stale_rs[..stale_rs_len],
                    &mut plain,
                    t0 + Duration::from_millis(9),
                )
                .is_none(),
            "clearing LS fence on reliable LS deflection must leave RS fence active"
        );

        // 5. After RS fence expiry, fresh RS deflection is allowed.
        let (fresh_rs, fresh_rs_len) = seal(
            &keys,
            6,
            &controller_payload(0, 1, 0x1000, 0, 0, (7000, 0), (5000, 0)),
        );
        assert!(
            table
                .open_into_at(
                    addr(50000),
                    &fresh_rs[..fresh_rs_len],
                    &mut plain,
                    t0 + RELIABLE_FENCE + Duration::from_millis(5),
                )
                .is_some()
        );
    }

    #[test]
    fn short_controller_payload_is_rejected_by_stream_fences() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let mut table = DirectInputTable::default();
        table.insert(1usize, &RIKEY, addr(50000));
        let t0 = Instant::now();
        let mut plain = [0u8; MAX_PAYLOAD_BYTES];

        // Reliable button-release fence active for controller 0.
        table.note_reliable_input(
            1usize,
            ReliableInput::Controller {
                controller: 0,
                active_mask: 1,
                buttons: 0,
                zero_axes: 0x0F,
            },
            t0,
        );

        // Truncated MULTI_CONTROLLER payload (< 34 bytes) must be fenced out instead of
        // returning true and bypassing button/axis fence validation.
        let mut short = [0u8; 20];
        short[0..4].copy_from_slice(&16u32.to_be_bytes());
        short[4..8].copy_from_slice(&12u32.to_le_bytes());
        short[10..12].copy_from_slice(&0u16.to_le_bytes());
        let (wire, wire_len) = seal(&keys, 1, &short);
        assert!(
            table
                .open_into_at(addr(50000), &wire[..wire_len], &mut plain, t0)
                .is_none()
        );
    }

    #[test]
    fn replay_memory_persists_across_disconnect_reconnect_and_prunes_ended_launches() {
        let keys = DirectInputKeys::derive(&RIKEY);
        let memory = DirectInputReplayMemory::default();
        assert!(memory.is_empty());

        let mut table = DirectInputTable::default();
        table.insert_with_replay(
            7usize,
            &RIKEY,
            addr(50000),
            memory.for_launch("launch-1", RIKEY),
        );
        assert!(!memory.is_empty());

        let mut plain = [0u8; MAX_PAYLOAD_BYTES];
        let mut additive_wires = Vec::new();
        for seq in 1..=5u32 {
            let mut wire = [0u8; MAX_DATAGRAM_BYTES];
            let len = seal_into(
                &keys.key,
                Header {
                    flags: FLAG_ADDITIVE,
                    session_tag: keys.session_tag,
                    seq,
                },
                &[0, 0, 0, 8, 7, 0, 0, 0, 0, seq as u8, 0, 0],
                &mut wire,
            )
            .unwrap();
            assert_eq!(
                table.open_into(addr(50000), &wire[..len], &mut plain),
                Some((7, 12))
            );
            additive_wires.push((wire, len));
        }
        let (gyro6, gyro6_len) = seal(&keys, 6, &gyro_payload(0, 1.0, 2.0, 3.0));
        assert!(
            table
                .open_into(addr(50000), &gyro6[..gyro6_len], &mut plain)
                .is_some()
        );

        // Simulate ENet disconnect + reconnect (new peer slot & source port) under the same launch.
        table.remove(7usize);
        table.insert_with_replay(
            9usize,
            &RIKEY,
            addr(50001),
            memory.for_launch("launch-1", RIKEY),
        );

        // Every previously accepted packet (seq <= 6) MUST be rejected after reconnect.
        for (wire, len) in &additive_wires {
            assert!(
                table
                    .open_into(addr(50001), &wire[..*len], &mut plain)
                    .is_none(),
                "replayed additive packet with seq <= N must be rejected after reconnect"
            );
        }
        assert!(
            table
                .open_into(addr(50001), &gyro6[..gyro6_len], &mut plain)
                .is_none(),
            "replayed superseding packet with seq <= N must be rejected after reconnect"
        );

        // Fresh packet seq = 7 succeeds on the reconnected peer.
        let (gyro7, gyro7_len) = seal(&keys, 7, &gyro_payload(0, 4.0, 5.0, 6.0));
        assert!(
            table
                .open_into(addr(50001), &gyro7[..gyro7_len], &mut plain)
                .is_some()
        );

        // Pruning ended launches removes launch-1; a distinct launch with the same rikey starts fresh.
        memory.retain_launches(std::iter::empty());
        assert!(memory.is_empty());
        table.remove(9usize);
        table.insert_with_replay(
            10usize,
            &RIKEY,
            addr(50002),
            memory.for_launch("launch-2", RIKEY),
        );
        let (wire1, len1) = &additive_wires[0];
        assert_eq!(
            table.open_into(addr(50002), &wire1[..*len1], &mut plain),
            Some((10, 12))
        );
    }
}
