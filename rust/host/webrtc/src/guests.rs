//! Guests of the console's browser stream (docs/browser-guests.md): the invite links the owner
//! hands out, the guests who joined with one, and each guest's socket and media transport.
//!
//! The owner signs in to the console and streams on its Stream page. While that stream runs, a
//! guest with a link opens `/guest/`, whose page signals over `/guest/signal`: the token first,
//! then an offer for the owner's very stream. The guest's transport follows the owner's
//! ([`Followers`]): the same encoded frames and Opus packets, packetized, encrypted and paced by
//! its own media thread, so a slow guest drops frames alone and never delays the owner. Its
//! controllers and keys go through the owner's input worker ([`GuestHandle`]), which checks them
//! against the invite's permission. The owner's stream ending ends every guest's.
//!
//! Nothing here reaches the console: the guest routes sit outside its sign-in, and a guest's
//! socket speaks only this module's few messages.

#[cfg(test)]
use super::sdp::VideoCodec;
use super::{input::InputHandle, media::Followers, sdp::OfferSpec};
use butterpollo_media_policy::audio::OpusLayout;
use butterpollo_session::webrtc::guests::{
    Invite, InviteError, Invites, Lookups, Permission, guest_name,
};
use butterpollo_stream::{
    state::{Session, Shared},
    webrtc_bridge::{GuestNetDeadlines, GuestNetworkState, InviteInfo, MAX_GUESTS},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::IpAddr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// The guest page's WebSocket subprotocol.
pub const PROTOCOL: &str = "rubylight.guest.v1";
/// Guest sockets that have not joined yet, in all and from one address (an IPv6 /64). A joined
/// guest's socket no longer counts: the guests already watching are never locked out.
const MAX_SOCKETS: usize = 16;
const MAX_SOCKETS_PER_PEER: usize = 4;
/// How long a page has to send its token, and to answer the offer. A page sends its token as
/// soon as the socket opens; one that does not counts as a wrong token.
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
/// How long an answered guest may take to connect its media.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a guest waits for its media port, which the guest before it may still hold.
const BIND_WAIT: Duration = Duration::from_secs(3);
/// Keyframes the guests may ask the owner's encoder for: at most one this often, between them
/// all. The encoder makes one picture for everyone, so a guest on a poor link must not keep the
/// owner's in keyframes: each guest also backs off on its own, from this up to 8 s while its
/// losses go on ([`keyframe_backoff`]). A guest that asks too soon is asked for again by its
/// transport.
pub const KEYFRAME_INTERVAL: Duration = Duration::from_secs(2);
const MAX_MESSAGE: usize = 64 * 1024;
/// How long the invite dialog's "On the internet" keeps the guest ports mapped before a link is
/// made with it: long enough to read what the router did and create the link.
pub const INTERNET_PREPARE: Duration = Duration::from_secs(120);

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The key sockets are counted under: the address, an IPv6 address by its /64.
fn peer_key(peer: IpAddr) -> IpAddr {
    match peer.to_canonical() {
        IpAddr::V6(address) => {
            std::net::Ipv6Addr::from(u128::from(address) & (u128::MAX << 64)).into()
        }
        v4 => v4,
    }
}

/// The owner's running console stream, which guests join.
#[derive(Clone)]
pub struct Owner {
    pub spec: OfferSpec,
    /// The multiopus layout the owner's browser answered with; None for stereo.
    pub audio_layout: Option<OpusLayout>,
    pub followers: Arc<Followers>,
    pub input: InputHandle,
    pub session: Weak<Session>,
    /// The address the host listens on, for [`crate::network::media_address`].
    pub bind: IpAddr,
    /// True when the owner watches over a networked WebRTC transport (adding 1 egress stream to
    /// the host's uplink); false for a PC-owned guest room that captures and encodes locally.
    pub networked_owner: bool,
}

/// Why the host ended a guest's stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    Kicked,
    Revoked,
    OwnerEnded,
    /// The same device rejoined with the same link: this earlier connection is replaced, so a
    /// rejoin never takes a second seat beside the ghost of the first.
    Replaced,
}

impl Leave {
    fn said(self) -> (&'static str, &'static str) {
        match self {
            Self::Kicked => ("kicked", "The host removed you from the stream."),
            Self::Revoked => ("revoked", "The host withdrew this invite link."),
            Self::OwnerEnded => ("ended", "The host's stream ended."),
            Self::Replaced => (
                "replaced",
                "You rejoined the stream, so this earlier connection ended.",
            ),
        }
    }
}

/// Why a guest could not join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinError {
    /// Too many wrong tokens from this address lately.
    RateLimited,
    /// No live invite has this token: wrong, expired or revoked.
    InvalidLink,
    NotStreaming,
    Full,
    /// Too many pages are opening sockets.
    Busy,
    /// The estimated uplink cannot carry another guest at this picture quality.
    OverBudget,
}

impl JoinError {
    fn said(self) -> (&'static str, String) {
        match self {
            Self::RateLimited => (
                "rate-limited",
                "Too many wrong links came from this network; wait a minute and try again.".into(),
            ),
            Self::InvalidLink => (
                "invalid-link",
                "This invite link does not work: it expired, the host withdrew it, or it was copied incompletely.".into(),
            ),
            Self::NotStreaming => (
                "not-streaming",
                "The host is not streaming right now. This page joins when the stream starts.".into(),
            ),
            Self::Full => (
                "full",
                format!("{MAX_GUESTS} guests are watching already; try again when one leaves."),
            ),
            Self::Busy => (
                "busy",
                "Too many guest pages are open on this host; try again shortly.".into(),
            ),
            Self::OverBudget => (
                "busy",
                "This host's connection cannot carry another guest at this picture quality; try again when fewer guests are watching, or ask the host to lower the stream's bitrate."
                    .into(),
            ),
        }
    }
}

/// A guest let in: who it is, the stream it joins, and where the host tells it to leave.
pub struct Admission {
    pub id: u64,
    /// Its place among the guests, which picks its media port.
    pub slot: u16,
    pub name: String,
    pub permission: Permission,
    pub owner: Owner,
    pub leave: UnboundedReceiver<Leave>,
    /// The address the owner put in the link, which the guest's media is offered at too.
    pub address: Option<String>,
}

struct Joined {
    slot: u16,
    name: String,
    permission: Permission,
    /// The link it joined with, listed while the guest watches even after the link expired.
    link: InviteInfo,
    since: u64,
    leave: UnboundedSender<Leave>,
    /// Its address by [`peer_key`], so the same device rejoining with the same link under
    /// the same name replaces this seat instead of taking a second one.
    peer: IpAddr,
    /// The last bitrate its transport's BWE estimated for it (kbps); the encode follows the
    /// smallest of these across guests.
    bwe_kbps: Option<u32>,
    /// The routed-link estimate for its address (kbps); 0 when unknown.
    uplink_kbps: u64,
}

struct Inner {
    invites: Invites,
    /// The address the owner put in each live link, by invite id.
    addresses: HashMap<String, String>,
    /// The links made for guests on the internet, by invite id, while they work or a guest
    /// watches with them: the guest ports stay mapped on the router for them.
    internet: HashSet<String>,
    /// Until when the invite dialog asked for the guest ports to be mapped before making a link.
    prepared_until: Option<Instant>,
    lookups: Lookups,
    /// The owner's stream and the number it was registered under.
    owner: Option<(u64, Owner)>,
    generation: u64,
    /// Latest owner transport BWE estimate (kbps) when the owner runs over WebRTC.
    /// `None` before the owner's BWE reports (or in a PC-owned guest room).
    owner_bwe_kbps: Option<u32>,
    /// Whether host bitrate adaptation (`bitrate_adaptation != off`) is enabled for the stream.
    bitrate_adaptation: bool,
    joined: BTreeMap<u64, Joined>,
    next_guest: u64,
    /// Sockets that have not joined, by address ([`MAX_SOCKETS`]); no entry for none.
    pending: HashMap<IpAddr, usize>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            invites: Invites::default(),
            addresses: HashMap::new(),
            internet: HashSet::new(),
            prepared_until: None,
            lookups: Lookups::default(),
            owner: None,
            generation: 0,
            owner_bwe_kbps: None,
            bitrate_adaptation: true,
            joined: BTreeMap::new(),
            next_guest: 0,
            pending: HashMap::new(),
        }
    }
}

/// The invites and guests of the host. Invites live in memory only: a restart revokes them all.
pub struct Guests {
    inner: Mutex<Inner>,
    /// Serializes BWE target computation and `Session::apply_webrtc_bwe_bitrate` across owner,
    /// guest, and guest-departure paths so stale estimates never overwrite newer ones.
    /// Lock order: always acquire `bwe_apply` before `inner`.
    bwe_apply: Mutex<()>,
    /// When a guest last had a keyframe asked for, in milliseconds after `epoch`; 0 for never.
    /// Outside the lock: the owner's frame thread asks when a guest's queue drops a frame.
    keyframe_at: AtomicU64,
    epoch: Instant,
    net: Arc<GuestNetworkState>,
}

/// Resolves whether host bitrate adaptation (`bitrate_adaptation != off`) is enabled for
/// `session`'s launch config (falling back to the host config).
pub(crate) fn bitrate_adaptation_for(h: &Shared, session: Option<&Session>) -> bool {
    if let Some(session) = session
        && let Ok(cfg) = butterpollo_stream::stream::effective_config(h, &session.launch)
    {
        return cfg.bitrate_adaptation() != butterpollo_config::config::BitrateAdaptation::Off;
    }
    h.config.read().unwrap().bitrate_adaptation()
        != butterpollo_config::config::BitrateAdaptation::Off
}

impl Default for Guests {
    fn default() -> Self {
        Self::with_network(Arc::new(GuestNetworkState::default()))
    }
}

impl Guests {
    /// Creates a [`Guests`] registry sharing `net` with [`butterpollo_stream::state::Host`].
    pub fn with_network(net: Arc<GuestNetworkState>) -> Self {
        Self {
            inner: Mutex::default(),
            bwe_apply: Mutex::default(),
            keyframe_at: AtomicU64::new(0),
            epoch: Instant::now(),
            net,
        }
    }

    fn sync_network(&self, inner: &mut Inner) {
        let now = unix_now();
        let instant = Instant::now();
        inner.prune(now);
        if inner.prepared_until.is_some_and(|until| until <= instant) {
            inner.prepared_until = None;
        }
        let open_until_unix = inner.invites.live(now).map(|invite| invite.expires).max();
        let internet_until_unix = inner
            .invites
            .live(now)
            .filter(|invite| inner.internet.contains(&invite.id))
            .map(|invite| invite.expires)
            .max();
        let joined_any = !inner.joined.is_empty();
        let joined_internet = inner
            .joined
            .values()
            .any(|guest| inner.internet.contains(&guest.link.id));
        self.net.update(GuestNetDeadlines {
            joined_any,
            joined_internet,
            open_until_unix,
            internet_until_unix,
            prepared_until: inner.prepared_until,
        });
    }
}

#[derive(Serialize)]
pub struct GuestInfo {
    pub id: u64,
    pub name: String,
    pub permission: Permission,
    pub invite: String,
    pub since: u64,
}

/// What the console's guest panel shows. Never a token: the host does not have them.
#[derive(Serialize)]
pub struct Status {
    pub streaming: bool,
    pub max_guests: u16,
    pub invites: Vec<InviteInfo>,
    pub guests: Vec<GuestInfo>,
    /// The codec id (`h264`, `hevc`, `av1`) of the stream guests join, while one runs: a
    /// guest browser that cannot decode it is refused with this named, so the panel can warn
    /// before a guest tries. None while nothing streams.
    pub codec: Option<String>,
}

impl Inner {
    /// Forget expired invites and the addresses of links that are gone. An internet link stays
    /// marked while a guest still watches with it, so its ports stay mapped.
    fn prune(&mut self, now: u64) {
        self.invites.prune(now);
        let Self {
            invites,
            addresses,
            internet,
            joined,
            ..
        } = self;
        addresses.retain(|id, _| invites.live(now).any(|invite| invite.id == *id));
        internet.retain(|id| {
            invites.live(now).any(|invite| invite.id == *id)
                || joined.values().any(|guest| guest.link.id == *id)
        });
    }

    fn min_guest_bwe(&self) -> Option<u32> {
        self.joined.values().filter_map(|j| j.bwe_kbps).min()
    }

    fn min_guest_uplink(&self) -> Option<u64> {
        self.joined
            .values()
            .map(|j| j.uplink_kbps)
            .filter(|u| *u > 0)
            .min()
    }

    fn ceiling_for(session: &Session, owner: Option<&Owner>) -> u32 {
        if session.config.bitrate_kbps > 0 {
            session.config.bitrate_kbps
        } else if let Some(owner) = owner {
            owner.spec.video.bitrate_kbps
        } else {
            u32::MAX
        }
    }

    fn restore_target_after_departure(&self, removed_had_bwe: bool) -> Option<(Arc<Session>, u32)> {
        if !self.bitrate_adaptation {
            return None;
        }
        let (_, owner) = self.owner.as_ref()?;
        let session = owner.session.upgrade()?;
        let guest_min = self.min_guest_bwe();
        if !removed_had_bwe && self.owner_bwe_kbps.is_none() && guest_min.is_none() {
            return None;
        }
        let owner_target = self
            .owner_bwe_kbps
            .unwrap_or_else(|| Self::ceiling_for(&session, Some(owner)));
        let target = guest_min.map_or(owner_target, |min| owner_target.min(min));
        Some((session, target))
    }

    /// Whether the guest ports should be mapped for the internet: the dialog asked within
    /// [`INTERNET_PREPARE`], an internet link works, or a guest who joined with one watches.
    #[cfg(test)]
    fn internet_wanted(&mut self, now: u64, instant: Instant) -> bool {
        self.prune(now);
        if self.prepared_until.is_some_and(|until| until <= instant) {
            self.prepared_until = None;
        }
        self.prepared_until.is_some() || !self.internet.is_empty()
    }
}

impl Guests {
    /// A new invite and its token, which only the caller ever sees. `address` is the one the
    /// owner puts in the link.
    pub fn create(
        &self,
        permission: Permission,
        lifetime: Duration,
        address: Option<String>,
    ) -> Result<(Invite, String), InviteError> {
        self.create_for(permission, lifetime, address, false)
    }

    /// [`create`](Self::create), and for `internet` keeps the guest ports mapped on the router
    /// while the link works or a guest watches with it.
    pub fn create_for(
        &self,
        permission: Permission,
        lifetime: Duration,
        address: Option<String>,
        internet: bool,
    ) -> Result<(Invite, String), InviteError> {
        let now = unix_now();
        let mut inner = self.inner.lock().unwrap();
        inner.prune(now);
        let (invite, token) =
            inner
                .invites
                .create(&mut rand::rngs::OsRng, permission, lifetime, now)?;
        if let Some(address) = address {
            inner.addresses.insert(invite.id.clone(), address);
        }
        if internet {
            inner.internet.insert(invite.id.clone());
            // The link now holds the ports the dialog asked for.
            inner.prepared_until = None;
            self.sync_network(&mut inner);
            drop(inner);
            self.net.bump_internet_round();
        } else {
            self.sync_network(&mut inner);
        }
        // With automatic port forwarding on, any link wants the guest ports: map them now.
        self.net.notify_mapping_changed();
        Ok((invite, token))
    }

    /// The invite dialog picked "On the internet": map the guest ports now, before a link is
    /// made, for [`INTERNET_PREPARE`], so it can show what the router did. Returns the request's
    /// number, which `MappingStatus::guest_round` reaches once the port mapping task has asked
    /// the router.
    pub fn prepare_internet(&self) -> u64 {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.prepared_until = Some(Instant::now() + INTERNET_PREPARE);
            self.sync_network(&mut inner);
        }
        self.net.bump_internet_round();
        let round = self.net.internet_round();
        self.net.notify_mapping_changed();
        round
    }

    /// Whether the guest ports should be mapped for guests on the internet now.
    pub fn internet_wanted(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.sync_network(&mut inner);
        self.net.internet_wanted()
    }

    /// The last request for the guest ports ([`prepare_internet`](Self::prepare_internet) or an
    /// internet link): the port mapping task reads it before it asks the router.
    pub fn internet_round(&self) -> u64 {
        self.net.internet_round()
    }

    /// Resolves when the guest ports became wanted or unwanted at once (a link made or revoked).
    pub async fn mapping_changed(&self) {
        self.net.mapping_changed().await;
    }

    /// Whether a guest page may load: a link is live or a guest is watching. Until the owner
    /// makes a link, the guest port answers nothing.
    pub fn open(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.sync_network(&mut inner);
        self.net.open()
    }

    pub fn status(&self) -> Status {
        let now = unix_now();
        let mut inner = self.inner.lock().unwrap();
        inner.prune(now);
        let mut invites: Vec<InviteInfo> = inner
            .invites
            .live(now)
            .map(|invite| InviteInfo::from_invite(invite, false))
            .collect();
        for invite in &mut invites {
            invite.internet = inner.internet.contains(&invite.id);
        }
        // An expired link lets nobody new in, but whoever joined with it is still watching: it
        // stays listed, so it can be revoked.
        for joined in inner.joined.values() {
            if invites.iter().all(|i| i.id != joined.link.id) {
                invites.push(joined.link.clone());
            }
        }
        self.sync_network(&mut inner);
        Status {
            streaming: inner.owner.is_some(),
            codec: inner
                .owner
                .as_ref()
                .map(|(_, owner)| owner.spec.video.codec.wire_id().to_string()),
            max_guests: MAX_GUESTS,
            invites,
            guests: inner
                .joined
                .iter()
                .map(|(id, joined)| GuestInfo {
                    id: *id,
                    name: joined.name.clone(),
                    permission: joined.permission,
                    invite: joined.link.id.clone(),
                    since: joined.since,
                })
                .collect(),
        }
    }

    /// Withdraw an invite: it opens nothing from now on, and whoever joined with it is
    /// disconnected, also after it expired. False when there was no such invite and nobody
    /// watches with it.
    pub fn revoke(&self, id: &str) -> bool {
        let (found, notify) = {
            let mut inner = self.inner.lock().unwrap();
            let before_open = self.net.open();
            let before_internet = self.net.internet_wanted();
            let mut found = inner.invites.revoke(id);
            inner.addresses.remove(id);
            // Its guests are told to leave; until they have, their media still needs the ports.
            if !inner.joined.values().any(|j| j.link.id == id) {
                inner.internet.remove(id);
            }
            for joined in inner.joined.values().filter(|j| j.link.id == id) {
                let _ = joined.leave.send(Leave::Revoked);
                found = true;
            }
            self.sync_network(&mut inner);
            let notify =
                self.net.open() != before_open || self.net.internet_wanted() != before_internet;
            (found, notify)
        };
        if notify {
            self.net.notify_mapping_changed();
        }
        found
    }

    /// Disconnect a guest; its link still works. False when there was no such guest.
    pub fn kick(&self, id: u64) -> bool {
        let inner = self.inner.lock().unwrap();
        let Some(joined) = inner.joined.get(&id) else {
            return false;
        };
        let _ = joined.leave.send(Leave::Kicked);
        true
    }

    /// The owner's stream started; guests of a stream it replaced are disconnected. Returns the
    /// number [`owner_ended`](Self::owner_ended) takes.
    pub fn owner_started(&self, owner: Owner) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.generation += 1;
        let generation = inner.generation;
        for joined in inner.joined.values() {
            let _ = joined.leave.send(Leave::OwnerEnded);
        }
        inner.owner = Some((generation, owner));
        inner.owner_bwe_kbps = None;
        self.keyframe_at.store(0, Ordering::Release);
        generation
    }

    /// The owner's stream `generation` ended: every guest is disconnected. Nothing happens for a
    /// stream that another replaced already.
    pub fn owner_ended(&self, generation: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.owner.as_ref().is_none_or(|(g, _)| *g != generation) {
            return;
        }
        inner.owner = None;
        inner.owner_bwe_kbps = None;
        for joined in inner.joined.values() {
            let _ = joined.leave.send(Leave::OwnerEnded);
        }
    }

    pub fn set_bitrate_adaptation(&self, enabled: bool) {
        self.inner.lock().unwrap().bitrate_adaptation = enabled;
    }

    pub fn bitrate_adaptation(&self) -> bool {
        self.inner.lock().unwrap().bitrate_adaptation
    }

    /// Let in the guest whose page sent `token` from `peer`, unless that address sent too many
    /// wrong ones lately: a right token waits out the limit too.
    pub fn join(
        &self,
        peer: IpAddr,
        token: &str,
        name: &str,
        now: Instant,
    ) -> Result<Admission, JoinError> {
        self.join_at(peer, token, name, now, unix_now(), 0)
    }

    /// [`join`](Self::join) with the routed-link estimate for `peer` (kbps, 0 when unknown):
    /// every watching transport carries the whole encode, so admission refuses a guest the
    /// estimated uplink plainly cannot carry beside the ones already watching.
    pub fn join_with_uplink(
        &self,
        peer: IpAddr,
        token: &str,
        name: &str,
        now: Instant,
        uplink_kbps: u64,
    ) -> Result<Admission, JoinError> {
        self.join_at(peer, token, name, now, unix_now(), uplink_kbps)
    }

    fn join_at(
        &self,
        peer: IpAddr,
        token: &str,
        name: &str,
        now: Instant,
        unix: u64,
        uplink_kbps: u64,
    ) -> Result<Admission, JoinError> {
        let (admission, replaced_bwe, followers_uplink) = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.lookups.allowed(peer, now) {
                return Err(JoinError::RateLimited);
            }
            let Some((mut link, permission)) = inner
                .invites
                .find(token, unix)
                .map(|invite| (InviteInfo::from_invite(invite, false), invite.permission))
            else {
                inner.lookups.failed(peer, now);
                return Err(JoinError::InvalidLink);
            };
            let Some((_, owner)) = inner.owner.clone() else {
                return Err(JoinError::NotStreaming);
            };
            // The same device rejoining with the same link replaces its earlier seat (the ghost a
            // dropped connection leaves behind) instead of consuming a second one: the earlier
            // connection is told to leave and its slot comes back before admission counts.
            //
            // The browser-guest protocol carries no device id, so the replacement key is the
            // strongest identity a seat has: the link, the peer address by `peer_key`, and the
            // name the guest page keeps for itself. Two guests behind one NAT with the same link
            // and the same typed name still replace each other, and a rejoin under a different
            // name takes a second seat instead of replacing the ghost (bounded by `MAX_GUESTS`
            // and the budget below); the ephemeral source port is no better, since a rejoin
            // arrives on a new connection with a new one.
            let peer = peer_key(peer);
            let name = guest_name(name);
            let replaced = inner
                .joined
                .iter()
                .find(|(_, j)| j.link.id == link.id && j.peer == peer && j.name == name)
                .map(|(id, j)| (*id, j.slot, j.leave.clone()));
            let slot = if let Some((_, old_slot, _)) = &replaced {
                *old_slot
            } else {
                let Some(slot) =
                    (0..MAX_GUESTS).find(|s| inner.joined.values().all(|j| j.slot != *s))
                else {
                    return Err(JoinError::Full);
                };
                slot
            };
            // Every transport carries the whole encode: the owner's screenshots plus each guest's.
            // With an uplink estimate in hand, a seat whose copy plainly does not fit beside the
            // others is refused here rather than joining to a picture nobody can carry. A
            // replacement is net-zero streams, and admission runs BEFORE the old seat is evicted,
            // so a rejoin refused here (over budget) keeps the seat it already had.
            if uplink_kbps > 0 {
                let owner_streams = u64::from(owner.networked_owner);
                let new_guest = u64::from(replaced.is_none());
                let streams = inner.joined.len() as u64 + owner_streams + new_guest;
                let encode = u64::from(owner.spec.video.bitrate_kbps);
                if crate::bwe::aggregate_egress_kbps(owner.spec.video.bitrate_kbps, streams as u32)
                    > uplink_kbps
                {
                    tracing::warn!(
                        streams,
                        encode_kbps = encode,
                        uplink_kbps,
                        "guest refused: the estimated uplink cannot carry another copy of the stream"
                    );
                    return Err(JoinError::OverBudget);
                }
            }
            let replaced_bwe = if let Some((old_id, _, old_leave)) = replaced {
                let _ = old_leave.send(Leave::Replaced);
                inner.joined.remove(&old_id).and_then(|old| old.bwe_kbps)
            } else {
                None
            };
            inner.next_guest += 1;
            let id = inner.next_guest;
            let (leave, receiver) = unbounded_channel();
            let address = inner.addresses.get(&link.id).cloned();
            link.internet = inner.internet.contains(&link.id);
            inner.joined.insert(
                id,
                Joined {
                    slot,
                    name: name.clone(),
                    permission,
                    link,
                    since: unix,
                    leave,
                    peer,
                    bwe_kbps: None,
                    uplink_kbps,
                },
            );
            self.sync_network(&mut inner);
            let followers_uplink = replaced_bwe.is_some().then(|| {
                (
                    owner.followers.clone(),
                    inner.min_guest_uplink().unwrap_or(0),
                )
            });
            (
                Admission {
                    id,
                    slot,
                    name,
                    permission,
                    owner,
                    leave: receiver,
                    address,
                },
                replaced_bwe,
                followers_uplink,
            )
        };
        if let Some((followers, uplink)) = followers_uplink {
            followers.set_uplink_kbps(uplink);
        }
        if replaced_bwe.is_some() {
            let _apply = self.bwe_apply.lock().unwrap();
            let restore = {
                let inner = self.inner.lock().unwrap();
                inner.restore_target_after_departure(true)
            };
            if let Some((session, target)) = restore {
                session.apply_webrtc_bwe_bitrate(target);
            }
        }
        Ok(admission)
    }

    /// A guest's stream ended, however it did.
    pub fn left(&self, id: u64) {
        let _apply = self.bwe_apply.lock().unwrap();
        let (notify, followers_uplink, restore) = {
            let mut inner = self.inner.lock().unwrap();
            let Some(removed) = inner.joined.remove(&id) else {
                return;
            };
            let before_open = self.net.open();
            let before_internet = self.net.internet_wanted();
            inner.prune(unix_now());
            self.sync_network(&mut inner);
            let notify =
                self.net.open() != before_open || self.net.internet_wanted() != before_internet;
            let followers_uplink = inner.owner.as_ref().map(|(_, owner)| {
                (
                    owner.followers.clone(),
                    inner.min_guest_uplink().unwrap_or(0),
                )
            });
            let restore = inner.restore_target_after_departure(removed.bwe_kbps.is_some());
            (notify, followers_uplink, restore)
        };
        if let Some((followers, uplink)) = followers_uplink {
            followers.set_uplink_kbps(uplink);
        }
        if let Some((session, target)) = restore
            && let Some((previous, applied)) = session.apply_webrtc_bwe_bitrate(target)
        {
            tracing::info!(
                guest = id,
                previous_kbps = previous,
                applied_kbps = applied,
                "restored shared stream bitrate after guest left"
            );
        }
        if notify {
            self.net.notify_mapping_changed();
        }
    }

    /// Record guest `id`'s latest BWE estimate (kbps) and update `session.bitrate` to
    /// `owner_target.min(min_guest_bwe)` when host bitrate adaptation is enabled.
    /// Returns `Some((previous_kbps, applied_kbps))` when `session.bitrate` changed.
    pub fn apply_guest_bwe(&self, id: u64, kbps: u32, session: &Session) -> Option<(u32, u32)> {
        let _apply = self.bwe_apply.lock().unwrap();
        let target = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.bitrate_adaptation {
                return None;
            }
            let joined = inner.joined.get_mut(&id)?;
            joined.bwe_kbps = Some(kbps);
            let min = inner.min_guest_bwe().unwrap_or(kbps);
            let owner_ref = inner.owner.as_ref().map(|(_, o)| o);
            let owner_target = inner
                .owner_bwe_kbps
                .unwrap_or_else(|| Inner::ceiling_for(session, owner_ref));
            owner_target.min(min)
        };
        session.apply_webrtc_bwe_bitrate(target)
    }

    /// Record the owner's latest BWE estimate (kbps) and update `session.bitrate` to
    /// `owner_kbps.min(min_guest_bwe)` when host bitrate adaptation is enabled.
    /// Returns `Some((previous_kbps, applied_kbps))` when `session.bitrate` changed.
    pub fn apply_owner_bwe(&self, session: &Session, target_kbps: u32) -> Option<(u32, u32)> {
        let _apply = self.bwe_apply.lock().unwrap();
        let effective = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.bitrate_adaptation {
                return None;
            }
            inner.owner_bwe_kbps = Some(target_kbps);
            inner
                .min_guest_bwe()
                .map_or(target_kbps, |min| target_kbps.min(min))
        };
        session.apply_webrtc_bwe_bitrate(effective)
    }

    /// Record guest `id`'s latest BWE estimate (kbps) and return the smallest estimate across
    /// the watching guests: the encode every transport forwards follows that minimum, so one
    /// guest on a poor link lowers the shared picture instead of drowning in it alone. None
    /// when no guest has reported yet.
    pub fn note_guest_bwe(&self, id: u64, kbps: u32) -> Option<u32> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(joined) = inner.joined.get_mut(&id) {
            joined.bwe_kbps = Some(kbps);
        }
        inner.min_guest_bwe()
    }

    /// The smallest guest BWE estimate reported so far; None when none has.
    pub fn min_guest_bwe(&self) -> Option<u32> {
        self.inner.lock().unwrap().min_guest_bwe()
    }

    /// The smallest routed-link uplink estimate among watching guests (kbps); None when every
    /// estimate is unknown.
    pub fn min_guest_uplink(&self) -> Option<u64> {
        self.inner.lock().unwrap().min_guest_uplink()
    }

    /// A guest in a seat, without its media.
    #[cfg(any(test, feature = "test-support"))]
    pub fn seat_for_test(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.next_guest += 1;
        let id = inner.next_guest;
        let link = InviteInfo {
            id: "test".into(),
            permission: Permission::View,
            created: 0,
            expires: u64::MAX,
            internet: false,
        };
        inner.joined.insert(
            id,
            Joined {
                slot: 0,
                name: "Guest".into(),
                permission: Permission::View,
                link,
                since: 0,
                leave: unbounded_channel().0,
                peer: peer_key(IpAddr::from([127, 0, 0, 1])),
                bwe_kbps: None,
                uplink_kbps: 0,
            },
        );
        self.sync_network(&mut inner);
        id
    }

    /// Ask the owner's encoder (`session`, the owner's) for a keyframe for a guest that lost its
    /// picture, unless a guest had one less than [`KEYFRAME_INTERVAL`] ago. False when it was
    /// not asked. Takes no lock: the owner's frame thread calls it.
    pub fn keyframe(&self, session: &Weak<Session>, now: Instant) -> bool {
        let at = now.saturating_duration_since(self.epoch).as_millis() as u64 + 1;
        let last = self.keyframe_at.load(Ordering::Acquire);
        if last != 0 && at.saturating_sub(last) < KEYFRAME_INTERVAL.as_millis() as u64 {
            return false;
        }
        let Some(session) = session.upgrade() else {
            return false;
        };
        if self
            .keyframe_at
            .compare_exchange(last, at, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        // The host's own request, not the client's: it is no evidence about the owner's network.
        session.request_host_keyframe();
        true
    }

    /// Count a socket from `peer` that has not joined yet. Refused while the address is waiting
    /// out wrong tokens, or too many sockets wait already.
    fn open_socket(&self, peer: IpAddr, now: Instant) -> Result<(), JoinError> {
        let mut inner = self.inner.lock().unwrap();
        if !inner.lookups.allowed(peer, now) {
            return Err(JoinError::RateLimited);
        }
        let key = peer_key(peer);
        let total: usize = inner.pending.values().sum();
        let count = inner.pending.get(&key).copied().unwrap_or(0);
        if total >= MAX_SOCKETS || count >= MAX_SOCKETS_PER_PEER {
            return Err(JoinError::Busy);
        }
        inner.pending.insert(key, count + 1);
        Ok(())
    }

    /// A socket from `peer` joined, or closed before it did.
    fn close_socket(&self, peer: IpAddr) {
        let mut inner = self.inner.lock().unwrap();
        let key = peer_key(peer);
        if let Some(count) = inner.pending.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                inner.pending.remove(&key);
            }
        }
    }

    /// A page from `peer` sent no token in time, or something else first: as a wrong token.
    fn unanswered(&self, peer: IpAddr, now: Instant) {
        self.inner.lock().unwrap().lookups.failed(peer, now);
    }
}

mod guards;
pub use guards::OwnerGuard;

pub mod keyframe_backoff;
pub mod room;

mod signal;
#[cfg(test)]
use signal::host_name;
pub use signal::upgrade;

#[cfg(test)]
mod tests;
