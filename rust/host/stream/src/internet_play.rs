//! Internet play on the host (`docs/internet-play.md`): what the port mapping did, the public
//! address STUN finds, the DHT rendezvous and hole-punched tunnels for paired devices, the
//! per-device secret that keys them, and `/internet-play/v1`, which hands a paired device on the
//! LAN what it needs to come back from outside.
//!
//! "Play over the internet" (`internet_play`) turns on STUN, the rendezvous and the tunnels.
//! Port mapping keeps following the `upnp` setting, and also asks PCP and NAT-PMP routers.

use crate::state::Shared;
use anyhow::{Context, Result};
use butterpollo_config::config::Config;
use rubylight_traverse::{
    self as traverse,
    host::{Device, HostConfig, HostService},
    record::{Nat, Ports},
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        LazyLock, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

mod reach;
#[cfg(test)]
use reach::{GuestHost, guest_reach_of};
pub use reach::{GuestReach, guest_reach};
use reach::{notes, public_ipv4};

/// The paired-device record field holding the device's rendezvous secret (64 hex digits).
pub const SECRET_FIELD: &str = "internet_play_secret";
/// `RustHostInternetPlayVersion` in serverinfo, and the version of `/internet-play/v1`.
pub const VERSION: u32 = 1;
pub const SERVERINFO_FIELD: &str = "RustHostInternetPlayVersion";
pub const ROUTE: &str = "/internet-play/v1";

pub fn enabled(config: &Config) -> bool {
    config.boolean("internet_play", false)
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PortState {
    pub protocol: String,
    pub port: u16,
    pub external: Option<u16>,
    pub reason: Option<String>,
}

/// What the port mapping task last did, for the console.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MappingStatus {
    pub enabled: bool,
    /// UPnP, PCP or NAT-PMP: whichever the router answered.
    pub method: Option<String>,
    pub external_ipv4: Option<IpAddr>,
    pub mapped: Vec<PortState>,
    pub failed: Vec<PortState>,
    /// Why nothing could be mapped.
    pub error: Option<String>,
    pub ipv6_method: Option<String>,
    pub ipv6_pinholes: usize,
    pub ipv6_error: Option<String>,
    /// Whether the port mapping task runs: `upnp` is on, or the WebRTC server is, for browser
    /// guests' links made for the internet. Not on a host that listens on this PC only.
    pub runs: bool,
    /// The browser guests' ports (docs/browser-guests.md), mapped only while a link needs them.
    pub guest_mapped: Vec<PortState>,
    pub guest_failed: Vec<PortState>,
    /// This PC's IPv6 address whose firewall pinholes let every guest port in.
    pub guest_ipv6: Option<std::net::Ipv6Addr>,
    /// The last request for the guest ports the task has asked the router about
    /// (`Guests::internet_round`).
    pub guest_round: u64,
}

static MAPPING: LazyLock<Mutex<MappingStatus>> =
    LazyLock::new(|| Mutex::new(MappingStatus::default()));
static SERVICE: RwLock<Option<HostService>> = RwLock::new(None);
/// The address the host listens on, kept from [`start`] so invites can start the rendezvous later.
static BIND: Mutex<Option<IpAddr>> = Mutex::new(None);
/// The task that keeps the rendezvous's devices current while it runs.
static REFRESH: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);
/// Whether the active rendezvous socket is IPv6/dual-stack and can carry IPv6 outer tunnels.
static HAS_IPV6_SOCKET: AtomicBool = AtomicBool::new(false);

/// The outer route state a stream reads from a running rendezvous: the read-mostly tunnel
/// snapshot. It answers per inner address, never `HostService::status()`, and never locks a
/// tunnel. Tests stand in for the rendezvous with their own connected/roamed/ended answers.
trait OuterRoutes {
    fn outer_peer(&self, inner: IpAddr) -> Option<SocketAddr>;
    fn outer_family(&self, inner: IpAddr) -> Option<bool>;
    fn revision(&self) -> u64;
}

impl OuterRoutes for HostService {
    fn outer_peer(&self, inner: IpAddr) -> Option<SocketAddr> {
        self.outer_peer_for_inner_ip(inner)
    }

    fn outer_family(&self, inner: IpAddr) -> Option<bool> {
        self.outer_is_ipv6_for_inner_ip(inner)
    }

    fn revision(&self) -> u64 {
        self.outer_route_revision()
    }
}

/// No rendezvous runs, so no tunnel has an outer path to answer for.
struct NoRoutes;

impl OuterRoutes for NoRoutes {
    fn outer_peer(&self, _inner: IpAddr) -> Option<SocketAddr> {
        None
    }

    fn outer_family(&self, _inner: IpAddr) -> Option<bool> {
        None
    }

    fn revision(&self) -> u64 {
        0
    }
}

/// The tunnel's outer address for `peer`, from `routes`: only a tunnelled peer rides one.
fn outer_endpoint_of(routes: &impl OuterRoutes, peer: IpAddr) -> Option<SocketAddr> {
    let inner = peer.to_canonical();
    crate::network::tunnelled_ip(inner)
        .then(|| routes.outer_peer(inner))
        .flatten()
}

/// Whether `peer`'s outer path uses IPv6 headers, from the family `routes` reports for its
/// tunnel. A tunnelled IPv4 loopback whose tunnel has no connected outer path yet reserves
/// IPv6's outer headers whenever this PC's rendezvous socket can carry them: the MTU budget
/// and wire pacing must never assume a narrower outer path than the punched one may be.
fn outer_ipv6_of(routes: &impl OuterRoutes, peer: IpAddr, has_ipv6_socket: bool) -> bool {
    let outer = peer.to_canonical();
    if outer.is_ipv6() {
        return true;
    }
    if !crate::network::tunnelled_ip(outer) {
        return false;
    }
    routes
        .outer_family(outer)
        .unwrap_or_else(|| traverse::peers::tunnel_range(outer) && has_ipv6_socket)
}

/// Whether the active rendezvous socket is IPv6/dual-stack and can carry IPv6 outer
/// tunnels. Lock-free: safe to read on the video send path while `SERVICE` is held.
pub(crate) fn has_ipv6_socket() -> bool {
    HAS_IPV6_SOCKET.load(Ordering::Acquire)
}

/// The connected outer endpoint of the internet play tunnel `peer` rides behind, or None
/// when the peer is not tunnelled or its tunnel is not connected.
pub(crate) fn peer_outer_endpoint(peer: IpAddr) -> Option<SocketAddr> {
    // Ordinary LAN/direct peers never touch the rendezvous service lock.
    let inner = peer.to_canonical();
    if !crate::network::tunnelled_ip(inner) {
        return None;
    }
    let routes = service();
    match routes.as_ref() {
        Some(routes) => outer_endpoint_of(routes, peer),
        None => outer_endpoint_of(&NoRoutes, peer),
    }
}

/// Whether `peer` (when tunnelled over loopback or shared-address mode) rides
/// an outer Internet Play path whose punched peer uses IPv6.
pub(crate) fn peer_outer_is_ipv6(peer: IpAddr) -> bool {
    // IPv6 outer headers and direct non-tunnelled peers need no rendezvous state:
    // answer on the video send path without acquiring the global `SERVICE` lock.
    let outer = peer.to_canonical();
    if outer.is_ipv6() {
        return true;
    }
    if !crate::network::tunnelled_ip(outer) {
        return false;
    }
    let has_ipv6_socket = has_ipv6_socket();
    let routes = service();
    match routes.as_ref() {
        Some(routes) => outer_ipv6_of(routes, peer, has_ipv6_socket),
        None => outer_ipv6_of(&NoRoutes, peer, has_ipv6_socket),
    }
}

/// Revision of the rendezvous's outer routes: connect, roam, disconnect and tunnel
/// replacement all advance it. 0 while no rendezvous runs.
pub(crate) fn outer_route_revision() -> u64 {
    let routes = service();
    routes.as_ref().map_or(0, |routes| routes.revision())
}

pub fn update_mapping(change: impl FnOnce(&mut MappingStatus)) {
    change(&mut MAPPING.lock().unwrap());
}

fn mapping() -> MappingStatus {
    MAPPING.lock().unwrap().clone()
}

fn service() -> Option<HostService> {
    SERVICE.read().unwrap().clone()
}

pub(super) fn bound_address() -> Option<IpAddr> {
    *BIND.lock().unwrap()
}

/// The public IPv4 address Moonlight stores as the PC's remote address (`ExternalIP`): the
/// router's own address when it is public, else the address STUN servers see.
pub fn external_ipv4() -> Option<IpAddr> {
    let mapped = mapping()
        .external_ipv4
        .filter(|address| public_ipv4(*address));
    mapped.or_else(|| {
        service()?
            .status()
            .public
            .iter()
            .map(SocketAddr::ip)
            .find(|address| public_ipv4(*address))
    })
}

fn nat_name(nat: Nat) -> &'static str {
    match nat {
        Nat::Unknown => "unknown",
        Nat::None => "none",
        Nat::Cone => "cone",
        Nat::Symmetric => "symmetric",
    }
}

/// `GET /api/internet-play`, the console's status card.
pub fn console_status(h: &Shared) -> Result<Value> {
    let config = h.config_snapshot();
    let mapping = mapping();
    let rendezvous = service().map(|service| service.status());
    let (public, nat) = rendezvous
        .as_ref()
        .map_or((Vec::new(), Nat::Unknown), |status| {
            (status.public.clone(), status.nat)
        });
    let notes = notes(&mapping, &public, nat);
    Ok(json!({
        "enabled": enabled(&config),
        "portMapping": config.boolean("upnp", false),
        "mapping": mapping,
        "externalIp": external_ipv4(),
        "rendezvous": rendezvous.map(|status| json!({
            "public": status.public,
            "nat": nat_name(status.nat),
            "stunError": status.stun_error,
            "devices": status.devices,
            "published": status.published,
            "dhtError": status.dht_error,
            "paths": status.paths.iter().map(|path| json!({
                "device": path.device,
                "peer": path.peer,
                "connected": path.connected,
            })).collect::<Vec<_>>(),
            "pathErrors": status.path_errors.iter().map(|(device, error)| json!({
                "device": device,
                "error": error,
            })).collect::<Vec<_>>(),
        })),
        "notes": notes,
    }))
}

pub(crate) fn ports(config: &Config) -> Result<Ports> {
    let ports = config.ports()?;
    Ok(Ports {
        http: ports.http,
        https: ports.https,
        rtsp: ports.rtsp,
        video: ports.video,
        audio: ports.audio,
        control: ports.control,
        mic: if config.boolean("stream_mic", true) {
            ports.mic
        } else {
            0
        },
    })
}

/// A stable id for a paired device: the SHA-256 of its certificate.
fn device_id(certificate: &str) -> String {
    hex::encode(sha2::Sha256::digest(certificate.trim().as_bytes()))
}

fn parse_secret(value: &Value) -> Option<[u8; 32]> {
    let bytes = hex::decode(value.as_str()?).ok()?;
    bytes.try_into().ok()
}

/// The devices that have a secret, for the rendezvous: every paired device's while Play over the
/// internet is on, else only those of devices paired from an invite; and the invites' own.
fn devices(h: &Shared) -> Vec<Device> {
    let all = enabled(&h.config_snapshot());
    let paired = h.paired.read().unwrap();
    let mut devices: Vec<Device> = Vec::new();
    for client in paired
        .clients
        .iter()
        .filter(|client| client.enabled && (all || crate::invites::invited_live(client)))
    {
        let Some(secret) = client.extra.get(SECRET_FIELD).and_then(parse_secret) else {
            continue;
        };
        let id = device_id(&client.cert);
        if !devices.iter().any(|device| device.id == id) {
            devices.push(Device {
                id,
                name: client.name.clone(),
                secret,
            });
        }
    }
    drop(paired);
    devices.extend(
        crate::invites::rendezvous(h)
            .into_iter()
            .map(|(id, name, secret)| Device { id, name, secret }),
    );
    devices
}

/// Whether the rendezvous should run: Play over the internet is on, or an invite or a device
/// paired from one needs it.
fn needed(h: &Shared) -> bool {
    enabled(&h.config_snapshot()) || crate::invites::need_rendezvous(h)
}

/// Gives the running rendezvous the devices and invites of now, and stops it once nothing needs
/// it.
pub fn refresh(h: &Shared) {
    let Some(service) = service() else { return };
    if needed(h) {
        service.set_devices(devices(h));
    } else if stop_unless_needed(h, false) {
        tracing::info!("Play over the internet stopped: no invite or invited device needs it");
    }
}

/// Whether a paired device's internet play is on: everyone's while the setting is on, else that
/// of a device paired from an invite until its time ends.
pub(crate) fn enabled_for(config: &Config, client: &butterpollo_session::state::Client) -> bool {
    enabled(config) || crate::invites::invited_live(client)
}

/// What a friend's first path can start from, for an invite's link: the ports, this PC's
/// addresses and the rendezvous's session and public endpoints when it runs.
pub(crate) struct Hints {
    pub ports: Ports,
    pub session: Option<[u8; 16]>,
    pub endpoints: Vec<SocketAddr>,
    pub nat: &'static str,
    pub ipv6: Vec<std::net::Ipv6Addr>,
    pub lan_ipv4: Vec<Ipv4Addr>,
    pub external_ipv4: Option<Ipv4Addr>,
    pub mapped_ports: bool,
}

/// Every streaming port forwarded under its own number.
fn mapped_ports(mapping: &MappingStatus) -> bool {
    mapping.failed.is_empty()
        && !mapping.mapped.is_empty()
        && mapping
            .mapped
            .iter()
            .all(|port| port.external == Some(port.port))
}

/// Whether an IPv4 address lies in the CGNAT / Shared Address Space range (`100.64.0.0/10`,
/// commonly used by Tailscale and carrier NATs).
fn is_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0xc0) == 64
}

/// Whether an interface name looks like a virtual bridge, container, or VPN tunnel rather than a
/// physical LAN adapter.
fn is_virtual_or_vpn_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "tailscale",
        "wireguard",
        "zerotier",
        "vpn",
        "vmware",
        "virtualbox",
        "vboxnet",
        "hamachi",
        "radmin",
        "loopback",
        "tap",
        "tun",
        "wintun",
        "warp",
        "teredo",
        "isatap",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn lan_ipv4_priority(name: &str, ip: Ipv4Addr) -> u8 {
    if ip.is_private() {
        if is_virtual_or_vpn_interface(name) {
            1
        } else {
            0
        }
    } else if is_cgnat(ip) {
        2
    } else {
        3
    }
}

fn prioritize_lan_ipv4(candidates: impl IntoIterator<Item = (String, Ipv4Addr)>) -> Vec<Ipv4Addr> {
    let mut ranked: Vec<(u8, Ipv4Addr)> = Vec::new();
    for (name, ip) in candidates {
        if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
            continue;
        }
        let prio = lan_ipv4_priority(&name, ip);
        if let Some(existing) = ranked.iter_mut().find(|(_, seen)| *seen == ip) {
            existing.0 = existing.0.min(prio);
        } else {
            ranked.push((prio, ip));
        }
    }
    ranked.sort_by_key(|(prio, _)| *prio);
    ranked.truncate(4);
    ranked.into_iter().map(|(_, ip)| ip).collect()
}

/// This PC's private/local IPv4 addresses on up interfaces, for a friend on the same network.
/// Prioritizes RFC1918 LAN addresses ahead of virtual/VPN, CGNAT, and public addresses before
/// keeping up to 4.
fn lan_ipv4_addresses() -> Vec<Ipv4Addr> {
    prioritize_lan_ipv4(
        if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|interface| interface.oper_status == if_addrs::IfOperStatus::Up)
            .filter_map(|interface| match interface.ip() {
                IpAddr::V4(ip) => Some((interface.name, ip)),
                IpAddr::V6(_) => None,
            }),
    )
}

/// Waits briefly for a freshly started rendezvous to complete its initial STUN discovery so an
/// invite link created right away already carries the PC's public endpoints and NAT type.
pub(crate) fn wait_for_stun(max_wait: Duration) {
    let Some(service) = service() else { return };
    let deadline = std::time::Instant::now() + max_wait;
    loop {
        let status = service.status();
        if !status.public.is_empty() || status.stun_error.is_some() {
            return;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(50).min(deadline - now));
    }
}

pub(crate) fn hints(config: &Config) -> Result<Hints> {
    let status = service().map(|service| (service.session(), service.status()));
    Ok(Hints {
        ports: ports(config)?,
        session: status.as_ref().map(|(session, _)| *session),
        endpoints: status
            .as_ref()
            .map(|(_, status)| status.public.clone())
            .unwrap_or_default(),
        nat: status
            .as_ref()
            .map_or("unknown", |(_, status)| nat_name(status.nat)),
        ipv6: ipv6_addresses(config)
            .iter()
            .filter_map(|ip| ip.parse().ok())
            .collect(),
        lan_ipv4: lan_ipv4_addresses(),
        external_ipv4: match external_ipv4() {
            Some(IpAddr::V4(ip)) => Some(ip),
            _ => None,
        },
        mapped_ports: mapped_ports(&mapping()),
    })
}

/// The device's secret, made and stored with its pairing the first time it asks.
fn secret(h: &Shared, certificate: &str) -> Result<[u8; 32]> {
    let mut paired = h.paired.write().unwrap();
    let matching =
        |client: &&mut butterpollo_session::state::Client| client.cert.trim() == certificate.trim();
    if let Some(secret) = paired
        .clients
        .iter_mut()
        .filter(matching)
        .find_map(|client| client.extra.get(SECRET_FIELD).and_then(parse_secret))
    {
        return Ok(secret);
    }
    let secret: [u8; 32] = traverse::crypto::random();
    let encoded = Value::String(hex::encode(secret));
    let mut previous = Vec::new();
    for (idx, client) in paired.clients.iter_mut().enumerate() {
        if client.cert.trim() == certificate.trim() {
            previous.push((
                idx,
                client
                    .extra
                    .insert(SECRET_FIELD.to_owned(), encoded.clone()),
            ));
        }
    }
    anyhow::ensure!(!previous.is_empty(), "the device is not paired");
    if let Err(error) = paired
        .save(&h.paired_path)
        .context("the internet play secret could not be saved")
    {
        for (idx, prior) in previous {
            let extra = &mut paired.clients[idx].extra;
            match prior {
                Some(value) => {
                    extra.insert(SECRET_FIELD.to_owned(), value);
                }
                None => {
                    extra.remove(SECRET_FIELD);
                }
            }
        }
        return Err(error);
    }
    drop(paired);
    if let Some(service) = service() {
        service.set_devices(devices(h));
    }
    Ok(secret)
}

/// Whether an IPv6 address on an interface named `name` is worth publishing in an invite:
/// a global address (`2000::/3`) that is not a Teredo (`2001:0000::/32`), 6to4
/// (`2002::/16`) or documentation (`2001:db8::/32`) one, and not carried by a
/// tunnel/virtual interface. Rotating privacy addresses pass this just as stable ones do:
/// `if_addrs` exposes no preferred/temporary lifetime flag to prefer stable addresses by,
/// so enumeration order is kept (see [`ipv6_addresses`]).
fn publishable_ipv6(name: &str, ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    if segments[0] & 0xe000 != 0x2000 {
        return false;
    }
    if segments[0] == 0x2002
        || (segments[0] == 0x2001 && (segments[1] == 0 || segments[1] == 0xdb8))
    {
        return false;
    }
    !is_virtual_or_vpn_interface(name)
}

/// The publishable IPv6 addresses of `candidates`, each once, at most four, in order.
fn prioritize_ipv6(candidates: impl IntoIterator<Item = (String, Ipv6Addr)>) -> Vec<String> {
    let mut out: Vec<Ipv6Addr> = Vec::new();
    for (name, ip) in candidates {
        if publishable_ipv6(&name, ip) && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out.truncate(4);
    out.into_iter().map(|ip| ip.to_string()).collect()
}

/// This PC's global IPv6 addresses, when the host listens on IPv6. Stable-over-temporary
/// ordering is not possible here: the address listing used exposes no lifetime or
/// temporary flag, so published candidates keep enumeration order, capped at four, with
/// tunnel, Teredo and 6to4 addresses excluded by [`publishable_ipv6`].
fn ipv6_addresses(config: &Config) -> Vec<String> {
    if !matches!(config.get("address_family", "ipv4"), "both" | "ipv6") {
        return Vec::new();
    }
    prioritize_ipv6(
        if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|interface| interface.oper_status == if_addrs::IfOperStatus::Up)
            .filter_map(|interface| match interface.ip() {
                IpAddr::V6(ip) => Some((interface.name, ip)),
                IpAddr::V4(_) => None,
            }),
    )
}

/// `GET /internet-play/v1` for a paired device (`certificate`, over HTTPS): the secret, the
/// host session, the public endpoints and ports. The device keeps it per host. A device paired
/// from an invite gets them while its time lasts, with the setting off too.
pub fn describe(h: &Shared, certificate: &str) -> Result<Value> {
    let config = h.config_snapshot();
    let invited = h
        .paired
        .read()
        .unwrap()
        .clients
        .iter()
        .any(|c| c.cert.trim() == certificate.trim() && crate::invites::invited_live(c));
    if invited {
        ensure(h);
    }
    let on = enabled(&config) || invited;
    let ports = ports(&config)?;
    let mapping = mapping();
    let mut answer = json!({
        "version": VERSION,
        "enabled": on,
        "portMapping": config.boolean("upnp", false),
        "externalIpv4": external_ipv4(),
        // A client derives every port from the base port: a mapping is usable only when the
        // router kept the port numbers.
        "mappedPorts": mapped_ports(&mapping),
        "ipv6": ipv6_addresses(&config),
        "ports": {
            "http": ports.http,
            "https": ports.https,
            "rtsp": ports.rtsp,
            "video": ports.video,
            "audio": ports.audio,
            "control": ports.control,
            "mic": ports.mic,
        },
    });
    if on {
        answer["secret"] = Value::String(hex::encode(secret(h, certificate)?));
        if let Some(service) = service() {
            let status = service.status();
            answer["session"] = Value::String(hex::encode(service.session()));
            answer["endpoints"] = json!(status.public);
            answer["nat"] = Value::String(nat_name(status.nat).to_owned());
        }
    }
    Ok(answer)
}

/// The rendezvous's handle for the host's end; stops whatever runs through [`InternetPlay::stop`].
pub struct InternetPlay(());

impl InternetPlay {
    pub fn stop(self) {
        stop_service();
    }
}

/// Stops the rendezvous unless something needs it, deciding under the service's lock so that an
/// invite made meanwhile, which starts it through [`ensure`], is never left without one. A call
/// from the refresh task itself leaves its own handle to end with it (`from_refresh`).
fn stop_unless_needed(h: &Shared, from_refresh: bool) -> bool {
    let mut running = SERVICE.write().unwrap();
    if needed(h) {
        return false;
    }
    let refresh = REFRESH.lock().unwrap().take();
    if let Some(refresh) = refresh
        && !from_refresh
    {
        refresh.abort();
    }
    let stopped = running.take();
    if stopped.is_some() {
        HAS_IPV6_SOCKET.store(false, Ordering::Release);
    }
    drop(running);
    if let Some(service) = stopped {
        service.stop();
    }
    true
}

/// Whether the rendezvous runs now.
pub(crate) fn running() -> bool {
    service().is_some()
}

/// Whether the host listens beyond this PC, so that the rendezvous can start at all.
pub(crate) fn bound() -> bool {
    BIND.lock().unwrap().is_some()
}

fn stop_service() {
    *BIND.lock().unwrap() = None;
    if let Some(refresh) = REFRESH.lock().unwrap().take() {
        refresh.abort();
    }
    HAS_IPV6_SOCKET.store(false, Ordering::Release);
    let stopped = SERVICE.write().unwrap().take();
    if let Some(service) = stopped {
        service.stop();
    }
}

/// Remembers where the host listens and starts STUN, the rendezvous and the tunnels when Play
/// over the internet is on or an invite needs them. None on a host that listens on this PC only.
pub fn start(h: Shared, bind: IpAddr) -> Option<InternetPlay> {
    if bind.is_loopback() {
        return None;
    }
    *BIND.lock().unwrap() = Some(bind);
    ensure(&h);
    Some(InternetPlay(()))
}

/// Starts the rendezvous when it is needed and not running.
pub(crate) fn ensure(h: &Shared) {
    if h.stop.load(Ordering::Acquire) {
        return;
    }
    let Some(bind) = *BIND.lock().unwrap() else {
        return;
    };
    if service().is_some() || !needed(h) {
        return;
    }
    let config = h.config_snapshot();
    let ports = match ports(&config) {
        Ok(ports) => ports,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "Play over the internet could not read the ports");
            return;
        }
    };
    // Tunnels connect to the host's own ports on loopback, from an address per device; a host
    // bound to one address is reached there instead.
    let (service_address, per_device_source) = if bind.is_unspecified() {
        (IpAddr::V4(Ipv4Addr::LOCALHOST), true)
    } else {
        (bind, false)
    };
    let node_bind = match bind {
        IpAddr::V4(ip) if !ip.is_unspecified() => SocketAddr::new(bind, 0),
        IpAddr::V6(ip) if !ip.is_unspecified() => SocketAddr::new(bind, 0),
        // Listening everywhere: one dual-stack socket when the host listens on IPv6 too
        // (`address_family = both` or `ipv6`), else the IPv4 socket it always had.
        _ if matches!(config.get("address_family", "ipv4"), "both" | "ipv6") => {
            traverse::node::any_dual_stack()
        }
        _ => traverse::node::any_ipv4(),
    };
    let has_ipv6_socket = node_bind.is_ipv6();
    let local_ipv6 = ipv6_addresses(&config)
        .iter()
        .filter_map(|address| address.parse().ok())
        .collect();
    let mut running = SERVICE.write().unwrap();
    if running.is_some() || h.stop.load(Ordering::Acquire) || BIND.lock().unwrap().is_none() {
        return;
    }
    let host = match HostService::start(HostConfig {
        ports,
        service: service_address,
        per_device_source,
        bind: node_bind,
        local_ipv6,
        stun_servers: traverse::server_list(
            config.get("internet_play_stun_servers", ""),
            traverse::STUN_SERVERS,
        ),
        bootstrap: traverse::DHT_BOOTSTRAP
            .iter()
            .map(|entry| (*entry).to_owned())
            .collect(),
    }) {
        Ok(host) => host,
        Err(error) => {
            tracing::warn!(%error, "Play over the internet could not open its UDP socket");
            return;
        }
    };
    *running = Some(host.clone());
    HAS_IPV6_SOCKET.store(has_ipv6_socket, Ordering::Release);
    drop(running);
    host.set_devices(devices(h));
    tracing::info!(
        local = ?host.local_addr().ok(),
        invites_only = !enabled(&config),
        "Play over the internet started"
    );
    let h = h.clone();
    let refresh = tokio::spawn(async move {
        let mut reported: Option<String> = None;
        let mut reported_paths: Vec<(String, String)> = Vec::new();
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let Some(service) = service() else { return };
            if !needed(&h) && stop_unless_needed(&h, true) {
                tracing::info!(
                    "Play over the internet stopped: no invite or invited device needs it"
                );
                return;
            }
            service.set_devices(devices(&h));
            // Log a changed state once, not every 15 s.
            let status = service.status();
            let summary = format!(
                "{:?} {} {:?} {:?}",
                status.public,
                nat_name(status.nat),
                status.stun_error,
                status.dht_error
            );
            if reported.as_ref() != Some(&summary) {
                if let Some(error) = status.stun_error.as_ref().or(status.dht_error.as_ref()) {
                    tracing::warn!(%error, "Play over the internet: devices outside this network may not reach this PC");
                } else {
                    tracing::info!(public = ?status.public, nat = nat_name(status.nat), published = status.published, "Play over the internet is reachable");
                }
                reported = Some(summary);
            }
            // A device's own path problem is no sign that others cannot reach this PC.
            for (device, error) in &status.path_errors {
                if !reported_paths
                    .iter()
                    .any(|(d, e)| d == device && e == error)
                {
                    tracing::info!(%device, %error, "Play over the internet: a device's path did not start");
                }
            }
            reported_paths = status.path_errors;
        }
    });
    {
        let running = SERVICE.read().unwrap();
        let mut slot = REFRESH.lock().unwrap();
        if running.is_some() {
            if let Some(previous) = slot.replace(refresh) {
                previous.abort();
            }
        } else {
            refresh.abort();
        }
    }
}

#[cfg(test)]
mod tests;
