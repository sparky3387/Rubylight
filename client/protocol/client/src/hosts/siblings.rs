//! Distinguish co-located services in the registry while keeping serverinfo IDs opaque.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nightjar_policy::hosts::{
    CandidateSlot, EndpointSlot, PollErrorKind, ProbeCandidate, is_tunnel_address, is_wan_candidate,
};

use crate::http::{InfoPath, certificate_sha256_der};

use super::manager::{HostManager, LinkAddOutcome};
use super::poll::{PollIpSuccess, try_poll_ip_cancellable};
use super::store::HostEntry;

// A literal server ID can itself end in "#123". Only records we marked when splitting
// a collision use a different local key. HostStore preserves this field across writes.
const SIBLING_OF: &str = "nightjar_sibling_of";

impl HostEntry {
    fn sibling(&self) -> Option<(&str, u16)> {
        let id = self.extra.get(SIBLING_OF)?.as_str()?;
        let (base, suffix) = self.shared.unique_id.rsplit_once('#')?;
        let port = suffix.parse::<u16>().ok()?;
        (id == base && !id.is_empty() && port != 0).then_some((id, port))
    }

    /// Exact serverinfo ID. Only a marked sibling has a different local registry key.
    pub fn server_id(&self) -> &str {
        self.sibling().map_or(&self.shared.unique_id, |(id, _)| id)
    }

    /// A literal ID resembling a local key or an unreadable pin must fail closed.
    pub(super) fn accepts_identity(&self, id: &str, cert: Option<&[u8]>) -> bool {
        self.server_id() == id
            && (self.shared.server_certificate.is_none()
                || cert.is_some_and(|der| self.server_certificate_der().as_deref() == Some(der)))
    }

    pub(super) fn set_host_key(&mut self, key: String, id: &str) {
        self.shared.unique_id = key;
        if self.shared.unique_id != id {
            self.extra.insert(SIBLING_OF.into(), id.into());
        } else {
            self.extra.remove(SIBLING_OF);
        }
    }

    fn primary(&self) -> Option<&EndpointSlot> {
        self.pinned_endpoint
            .as_ref()
            .or(self.local_endpoint.as_ref())
            .or(self.manual_endpoint.as_ref())
            .or(self.ipv6_endpoint.as_ref())
    }
}

fn same_address(a: &str, b: &str) -> bool {
    fn ip(s: &str) -> Option<IpAddr> {
        if s.eq_ignore_ascii_case("localhost") {
            return Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        }
        s.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .ok()
            .map(|ip| ip.to_canonical())
    }
    a.eq_ignore_ascii_case(b) || matches!((ip(a), ip(b)), (Some(x), Some(y)) if x == y)
}

fn matches(ep: &EndpointSlot, probe: &ProbeCandidate) -> bool {
    ep.port == probe.port && same_address(&ep.address, &probe.address)
}

/// A discovery does not know its server ID until the HTTP response arrives. Keep
/// removal stamps only while discoveries that could predate them are in flight.
#[derive(Default)]
pub(super) struct Removals {
    active: Arc<()>,
    sequence: u64,
    removed: HashMap<String, u64>,
}

impl Removals {
    pub(super) fn begin(&mut self) -> (Arc<()>, u64) {
        if Arc::strong_count(&self.active) == 1 {
            self.removed.clear();
        }
        (self.active.clone(), self.sequence)
    }

    pub(super) fn forget(&mut self, id: &str) {
        if Arc::strong_count(&self.active) > 1 {
            self.sequence += 1;
            self.removed.insert(id.to_owned(), self.sequence);
        }
    }

    pub(super) fn check(&self, id: &str, start: u64) -> Result<(), LinkAddOutcome> {
        if self.removed.get(id).is_some_and(|&seq| seq > start) {
            return Err(LinkAddOutcome::Unreachable);
        }
        Ok(())
    }
}

/// Only the fields that can affect target selection need rechecking at commit.
#[derive(PartialEq, Eq)]
pub(super) struct Service {
    pub(super) key: String,
    primary: Option<EndpointSlot>,
    known_route: bool,
    cert: Option<Vec<u8>>,
}

impl Service {
    /// An unpaired service has no pin yet and could share the same certificate.
    fn may_share_pin(&self, other: &Self) -> bool {
        other.cert.is_none() || other.cert == self.cert
    }

    fn established_route(&self, probe: &ProbeCandidate) -> bool {
        if is_wan_candidate(probe) || is_tunnel_address(&probe.address) {
            self.known_route
        } else {
            self.primary
                .as_ref()
                .is_some_and(|ep| ep.port == probe.port)
        }
    }

    /// After an address change a copied certificate authenticates several local
    /// records. Require a unique prior service port, or the exact saved WAN route.
    fn verified_target<'a>(
        &'a self,
        services: &'a [Self],
        probe: &ProbeCandidate,
    ) -> Result<&'a Self, LinkAddOutcome> {
        // Only the pinned record's own address proves a port-only move.
        // An unpaired sibling may move first and share its certificate.
        let same_pc = self
            .primary
            .as_ref()
            .is_some_and(|ep| same_address(&ep.address, &probe.address));
        let ambiguous = services
            .iter()
            .any(|s| s != self && (s.cert == self.cert || (s.cert.is_none() && !same_pc)));
        let mut matches = services
            .iter()
            .filter(|s| self.may_share_pin(s))
            .filter(|s| s.established_route(probe));
        match (matches.next(), matches.next()) {
            (Some(only), None) => Ok(only),
            (None, _) if !ambiguous => Ok(self),
            _ => Err(LinkAddOutcome::CertificateMismatch),
        }
    }
}

impl HostManager {
    /// Called once under removal_lock. Include legacy entries written after open
    /// and fail closed on conflicting disk and live identities.
    pub(super) fn load_services(&self, id: &str) -> Result<(), LinkAddOutcome> {
        for mut entry in self.inner.store.all() {
            let key = &entry.shared.unique_id;
            if !possible_key(key, id) {
                continue;
            }
            if let Some(arc) = self.get_tuple(key) {
                let t = arc.lock().unwrap_or_else(|e| e.into_inner());
                let live = &t.snapshot.entry;
                if entry.server_id() != live.server_id()
                    || (entry.shared.server_certificate != live.shared.server_certificate
                        && !entry.accepts_identity(
                            live.server_id(),
                            live.server_certificate_der().as_deref(),
                        ))
                {
                    return Err(LinkAddOutcome::CertificateMismatch);
                }
            } else {
                entry.sync_slots_from_shared();
                self.upsert_tuple(entry);
            }
        }
        Ok(())
    }

    pub(super) fn services(
        &self,
        id: &str,
        probe: &ProbeCandidate,
    ) -> Result<Vec<Service>, LinkAddOutcome> {
        let tuples = self.inner.tuples.lock().unwrap_or_else(|e| e.into_inner());
        let mut services = Vec::new();
        for (key, arc) in tuples.iter() {
            if !possible_key(key, id) {
                continue;
            }
            let t = arc.lock().unwrap_or_else(|e| e.into_inner());
            let entry = &t.snapshot.entry;
            if entry.server_id() != id {
                if key == id {
                    return Err(LinkAddOutcome::CertificateMismatch);
                }
                continue;
            }
            let cert = entry.server_certificate_der();
            if entry.shared.server_certificate.is_some() && cert.is_none() {
                return Err(LinkAddOutcome::CertificateMismatch);
            }
            let routes = [
                entry.local_endpoint.as_ref(),
                entry.manual_endpoint.as_ref(),
                entry.ipv6_endpoint.as_ref(),
                entry.remote_endpoint.as_ref(),
                entry.pinned_endpoint.as_ref(),
            ];
            // Flat legacy alternatives belong to the primary address only if
            // there is no typed slot assigning that port to a different address.
            let known_route = routes.iter().flatten().any(|ep| matches(ep, probe))
                || (entry.shared.other_http_ports.contains(&probe.port)
                    && same_address(&entry.shared.address, &probe.address)
                    && !routes.iter().flatten().any(|ep| ep.port == probe.port));
            services.push(Service {
                key: key.clone(),
                primary: entry.primary().cloned(),
                known_route,
                cert,
            });
        }
        services.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        Ok(services)
    }

    /// Probe outside all registry locks. A changed port alone is a migration.
    /// Only split when both local services answer with distinct HTTPS endpoints.
    pub(super) fn resolve_service(
        &self,
        services: &[Service],
        discovery: &PollIpSuccess,
        link: Option<[u8; 32]>,
        sibling: &str,
    ) -> Result<(String, PollIpSuccess), LinkAddOutcome> {
        let id = &discovery.info.unique_id;
        let probe = &discovery.candidate;
        let owner = services
            .iter()
            .find(|s| s.primary.as_ref().is_some_and(|ep| matches(ep, probe)));
        let check = |candidate: &ProbeCandidate, cert: Option<&[u8]>| {
            try_poll_ip_cancellable(
                &self.inner.pool,
                candidate,
                Some(id),
                cert,
                true,
                Some(&self.inner.shutdown_cancel),
            )
        };
        let mut tls = probe.clone();
        tls.https_port = discovery.info.https_port;
        let colocated = |old: &EndpointSlot| {
            !is_wan_candidate(probe)
                && !is_tunnel_address(&probe.address)
                && old.port != probe.port
                && same_address(&old.address, &probe.address)
        };
        let distinct = |s: &Service| {
            let Some(old) = s.primary.as_ref().filter(|old| colocated(old)) else {
                return false;
            };
            let previous = ProbeCandidate {
                slot: CandidateSlot::Local,
                address: old.address.clone(),
                port: old.port,
                https_port: 0,
            };
            check(&previous, s.cert.as_deref()).is_ok_and(|win| {
                (s.cert.is_none() || win.path == InfoPath::Pinned)
                    && win.info.https_port != tls.https_port
            })
        };
        let mut split = false;
        for service in services {
            if owner.is_some_and(|s| s != service) {
                continue;
            }
            let Some(cert) = &service.cert else {
                if owner.is_some() {
                    return Ok((service.key.clone(), discovery.clone()));
                }
                continue;
            };
            let conflicts = link.is_some_and(|sha| certificate_sha256_der(cert) != sha);
            // With a single saved PC and no possible local collision the link
            // already contradicts its pin, regardless of HTTPS reachability.
            if conflicts
                && (owner.is_some()
                    || (services.len() == 1 && !service.primary.as_ref().is_some_and(colocated)))
            {
                return Err(LinkAddOutcome::CertificateMismatch);
            }
            match check(&tls, Some(cert)) {
                Ok(mut win) => {
                    if conflicts {
                        return Err(LinkAddOutcome::CertificateMismatch);
                    }
                    if !matches!(win.path, InfoPath::Pinned | InfoPath::Refused) {
                        return Err(LinkAddOutcome::CertificateMismatch);
                    }
                    let service = match owner {
                        Some(owner) => owner,
                        None => service.verified_target(services, probe)?,
                    };
                    if service.cert.is_none() {
                        return Ok((service.key.clone(), discovery.clone()));
                    }
                    // A distinct live service can share a certificate while
                    // refusing this client. It starts as an unpaired sibling.
                    if distinct(service) {
                        split = true;
                        continue;
                    }
                    // A port match alone cannot authorize revocation. A
                    // unique pin still identifies its owner after DHCP.
                    if owner.is_none()
                        && !win.paired()
                        && services
                            .iter()
                            .any(|s| s != service && service.may_share_pin(s))
                    {
                        return Err(LinkAddOutcome::CertificateMismatch);
                    }
                    // A client refused by its pinned host may start re-pairing
                    // through a matching link. Never accept HTTP pairing claims.
                    if win.path == InfoPath::Refused {
                        if link.is_none() {
                            return Err(LinkAddOutcome::CertificateMismatch);
                        }
                        win.should_clear_cert = true;
                    }
                    return Ok((service.key.clone(), win));
                }
                Err(err) if err.kind == PollErrorKind::CertificateMismatch && owner.is_none() => {}
                Err(err) => {
                    return Err(if err.kind == PollErrorKind::CertificateMismatch {
                        LinkAddOutcome::CertificateMismatch
                    } else {
                        LinkAddOutcome::Unreachable
                    });
                }
            }
        }

        // After DHCP the unpaired sibling may have its own certificate. Reuse
        // its established service port only after checking every saved pin.
        if !split && owner.is_none() && services.len() > 1 {
            let mut routes = services.iter().filter(|s| s.established_route(probe));
            if let (Some(only), None) = (routes.next(), routes.next())
                && only.cert.is_none()
            {
                return Ok((only.key.clone(), discovery.clone()));
            }
        }
        // A stale alternate on one host cannot overrule another host's pin.
        if !split && let Some(known) = services.iter().find(|s| s.known_route) {
            if known.cert.is_none() {
                return Ok((known.key.clone(), discovery.clone()));
            }
            // A different pin at an old manual route may be a new service
            // while the migrated primary is still answering independently.
            if !distinct(known) {
                return Err(LinkAddOutcome::CertificateMismatch);
            }
            split = true;
        }
        let split = split || services.iter().any(distinct);
        let key = if services.is_empty() || split {
            if services.iter().any(|s| s.key == *id) {
                sibling
            } else {
                id
            }
        } else if let [only] = services
            && only.cert.is_none()
        {
            &only.key
        } else {
            return Err(LinkAddOutcome::CertificateMismatch);
        };
        // A moved sibling keeps its key. If that port is reused, allocate a
        // vacant numeric suffix. Neither the suffix nor a literal ID is a route.
        let key = if split && self.get_tuple(key).is_some() {
            let tuples = self.inner.tuples.lock().unwrap_or_else(|e| e.into_inner());
            (1..=u16::MAX)
                .map(|n| format!("{id}#{n}"))
                .find(|key| !tuples.contains_key(key))
                .ok_or(LinkAddOutcome::CertificateMismatch)?
        } else {
            key.to_owned()
        };
        Ok((key, discovery.clone()))
    }

    /// A sibling's primary address and port outrank stale alternate slots. The
    /// local key's suffix alone says nothing about a WAN remap or tunnel port.
    pub(super) fn owns_endpoint(&self, entry: &HostEntry, probe: &ProbeCandidate) -> bool {
        self.owns_route(entry, &probe.address, probe.port)
    }

    pub(super) fn owns_route(&self, entry: &HostEntry, address: &str, port: u16) -> bool {
        if !self.inner.has_siblings.load(Ordering::Acquire) {
            return true;
        }
        let id = entry.server_id();
        if id.is_empty() {
            return true;
        }
        let tuples = self.inner.tuples.lock().unwrap_or_else(|e| e.into_inner());
        !tuples.iter().any(|(key, arc)| {
            if key == &entry.shared.unique_id || !possible_key(key, id) {
                return false;
            }
            let t = arc.lock().unwrap_or_else(|e| e.into_inner());
            let other = &t.snapshot.entry;
            other.server_id() == id
                && other
                    .primary()
                    .is_some_and(|ep| ep.port == port && same_address(&ep.address, address))
        })
    }
}

fn possible_key(key: &str, id: &str) -> bool {
    key == id || key.strip_prefix(id).is_some_and(|s| s.starts_with('#'))
}
