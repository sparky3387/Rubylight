//! IGDv2 WANIPv6FirewallControl. Leases are finite and IDs belong to this host.
use super::{Mapping, Protocol};
use anyhow::{Context, Result, bail};
use reqwest::{Client, Url};
use std::{
    net::{IpAddr, Ipv6Addr, SocketAddrV6},
    time::{Duration, Instant},
};
use xmltree::{Element, XMLNode};
const SERVICE: &str = "urn:schemas-upnp-org:service:WANIPv6FirewallControl:1";
fn child(element: &Element, name: &str) -> Option<String> {
    element
        .get_child(name)?
        .get_text()
        .map(|text| text.into_owned())
}
fn descendant<'a>(
    element: &'a Element,
    predicate: &impl Fn(&Element) -> bool,
    depth: usize,
) -> Option<&'a Element> {
    if depth > 16 {
        return None;
    }
    if predicate(element) {
        return Some(element);
    }
    element
        .children
        .iter()
        .filter_map(XMLNode::as_element)
        .find_map(|child| descendant(child, predicate, depth + 1))
}
fn control_url(bytes: &[u8], location: &Url) -> Result<Url> {
    let root = super::upnp::xml(bytes)?;
    let service = descendant(
        &root,
        &|node| node.name == "service" && child(node, "serviceType").as_deref() == Some(SERVICE),
        0,
    )
    .context("IGD has no IPv6 firewall service")?;
    let base = match child(&root, "URLBase").filter(|text| !text.trim().is_empty()) {
        Some(base) => location.join(base.trim())?,
        None => location.clone(),
    };
    let url = base.join(
        child(service, "controlURL")
            .context("IPv6 firewall controlURL missing")?
            .trim(),
    )?;
    if url.scheme() != location.scheme()
        || !matches!(url.scheme(), "http" | "https")
        || url.host_str() != location.host_str()
        || url.port_or_known_default() != location.port_or_known_default()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("IPv6 control URL does not belong to the discovered IGD");
    }
    Ok(url)
}
async fn soap(
    client: &Client,
    url: &Url,
    action: &str,
    arguments: &[(&str, String)],
) -> Result<Element> {
    let fields: String = arguments
        .iter()
        .map(|(key, value)| {
            format!(
                "<{key}>{}</{key}>",
                value
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            )
        })
        .collect();
    let body = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{SERVICE}\">{fields}</u:{action}></s:Body></s:Envelope>"
    );
    let response = client
        .post(url.clone())
        .header("SOAPAction", format!("\"{SERVICE}#{action}\""))
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .body(body)
        .send()
        .await?;
    let status = response.status();
    let root = super::upnp::xml(&super::upnp::bytes(response).await?)?;
    if let Some(error) = descendant(&root, &|node| node.name == "UPnPError", 0) {
        bail!(
            "IPv6 UPnP {action} failed: {} {}",
            child(error, "errorCode").unwrap_or_default(),
            child(error, "errorDescription").unwrap_or_default()
        );
    }
    if !status.is_success() {
        bail!("IPv6 UPnP {action} failed ({status})");
    }
    let name = format!("{action}Response");
    descendant(&root, &|node| node.name == name, 0)
        .cloned()
        .context("IPv6 UPnP response action mismatch")
}
pub(super) struct Renewed {
    pub(super) opened: usize,
    pub(super) mappings: Vec<Mapping>,
    pub(super) error: Option<anyhow::Error>,
}

pub(super) struct Firewall {
    client: Client,
    url: Url,
    local: Ipv6Addr,
    leases: Vec<(Mapping, u16, Instant)>,
}
impl Firewall {
    pub(super) async fn from_location(
        client: Client,
        location: Url,
        local: Ipv6Addr,
    ) -> Result<Self> {
        let response = client
            .get(location.clone())
            .send()
            .await?
            .error_for_status()?;
        let url = control_url(&super::upnp::bytes(response).await?, &location)?;
        let status = soap(&client, &url, "GetFirewallStatus", &[]).await?;
        if child(&status, "InboundPinholeAllowed").as_deref() != Some("1") {
            bail!("IGD does not permit IPv6 pinholes");
        }
        Ok(Self {
            client,
            url,
            local,
            leases: Vec::new(),
        })
    }
    /// This PC's global address the pinholes are for.
    pub(super) fn local(&self) -> Ipv6Addr {
        self.local
    }
    pub(super) async fn renew(&mut self, mappings: &[Mapping]) -> Renewed {
        // Pinholes no longer wanted (the browser guests' once their links are gone) close now
        // rather than at the end of their lease.
        let now = Instant::now();
        let mut kept = Vec::new();
        for (mapping, id, deadline) in std::mem::take(&mut self.leases) {
            if mappings.contains(&mapping) {
                kept.push((mapping, id, deadline));
            } else if deadline > now
                && let Err(error) = soap(
                    &self.client,
                    &self.url,
                    "DeletePinhole",
                    &[("UniqueID", id.to_string())],
                )
                .await
            {
                tracing::debug!(%error, port = mapping.port, "an IPv6 pinhole no longer wanted closes with its lease");
            }
        }
        self.leases = kept;
        let mut opened = 0;
        let mut opened_mappings = Vec::with_capacity(mappings.len());
        let mut last_error = None;
        for &mapping in mappings {
            // Re-adding the tuple renews its lease and returns its current ID;
            // this also recovers safely after a router reboot or lease expiry.
            let added = async {
                let response = soap(
                    &self.client,
                    &self.url,
                    "AddPinhole",
                    &[
                        ("RemoteHost", String::new()),
                        ("RemotePort", "0".into()),
                        ("InternalClient", self.local.to_string()),
                        ("InternalPort", mapping.port.to_string()),
                        (
                            "Protocol",
                            if mapping.protocol == Protocol::TCP {
                                "6"
                            } else {
                                "17"
                            }
                            .into(),
                        ),
                        ("LeaseTime", "120".into()),
                    ],
                )
                .await?;
                let id: u16 = child(&response, "UniqueID")
                    .context("IPv6 pinhole ID missing")?
                    .parse()?;
                anyhow::Ok(id)
            }
            .await;
            match added {
                Ok(id) => {
                    opened += 1;
                    opened_mappings.push(mapping);
                    self.leases.retain(|(old, _, _)| *old != mapping);
                    self.leases
                        .push((mapping, id, Instant::now() + Duration::from_secs(120)));
                }
                Err(error) => {
                    tracing::debug!(port = mapping.port, protocol = ?mapping.protocol, %error, "IPv6 pinhole refused or unavailable");
                    last_error = Some(error);
                }
            }
        }
        Renewed {
            opened,
            mappings: opened_mappings,
            error: last_error,
        }
    }
    pub(super) async fn close(&mut self) -> Result<()> {
        let mut error = None;
        for (_, id, deadline) in self.leases.drain(..) {
            if deadline <= Instant::now() {
                continue;
            }
            if let Err(e) = soap(
                &self.client,
                &self.url,
                "DeletePinhole",
                &[("UniqueID", id.to_string())],
            )
            .await
            {
                error = Some(e);
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
/// Whether an IPv6 address is a normal global unicast address suitable for LAN/IGD
/// firewall pinholes (excludes Teredo `2001:0::/32`, 6to4 `2002::/16`, and RFC 3849
/// documentation `2001:db8::/32`).
pub(super) fn routable_global_ipv6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] & 0xe000 == 0x2000
        && !(s[0] == 0x2001 && s[1] == 0)
        && s[0] != 0x2002
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
}

pub(super) async fn discover(bind: IpAddr) -> Result<Firewall> {
    let search_deadline = Instant::now() + Duration::from_secs(10);
    let gateways: Vec<Ipv6Addr> = super::default_gateways()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V6(v6) => Some(v6),
            IpAddr::V4(_) => None,
        })
        .collect();
    for interface in if_addrs::get_if_addrs()?
        .into_iter()
        .filter(|i| {
            i.oper_status == if_addrs::IfOperStatus::Up
                && matches!(
                    i.ip(),
                    IpAddr::V6(ip)
                        if routable_global_ipv6(ip)
                            && (bind.is_unspecified() || bind == IpAddr::V6(ip))
                )
        })
        .take(8)
    {
        if Instant::now() >= search_deadline {
            break;
        }
        let IpAddr::V6(local) = interface.ip() else {
            continue;
        };
        let Some(index) = interface.index else {
            continue;
        };
        let Ok(socket) = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, None)
        else {
            continue;
        };
        if socket.set_only_v6(true).is_err()
            || socket.set_multicast_if_v6(index).is_err()
            || socket.set_multicast_hops_v6(2).is_err()
            || socket
                .bind(&SocketAddrV6::new(local, 0, 0, index).into())
                .is_err()
            || socket.set_nonblocking(true).is_err()
        {
            tracing::debug!(%local, index, "skipping IPv6 interface for SSDP discovery");
            continue;
        }
        let Ok(socket) = tokio::net::UdpSocket::from_std(socket.into()) else {
            continue;
        };
        let query = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: [FF02::C]:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {SERVICE}\r\n\r\n"
        );
        if socket
            .send_to(
                query.as_bytes(),
                SocketAddrV6::new("ff02::c".parse()?, 1900, 0, index),
            )
            .await
            .is_err()
        {
            continue;
        }
        let deadline = (Instant::now() + Duration::from_secs(2)).min(search_deadline);
        let mut response = [0; 4096];
        let Ok(client) = Client::builder()
            .local_address(IpAddr::V6(local))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
        else {
            continue;
        };
        for _ in 0..16 {
            let Ok(Ok((count, peer))) = tokio::time::timeout(
                deadline.saturating_duration_since(Instant::now()),
                socket.recv_from(&mut response),
            )
            .await
            else {
                break;
            };
            let location = std::str::from_utf8(&response[..count])
                .ok()
                .and_then(|text| {
                    text.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("location")
                            .then(|| Url::parse(value.trim()).ok())
                            .flatten()
                    })
                });
            if let Some(location) = location
                && discovered_location_for_gateways(&location, peer.ip(), local, &gateways)
                && let Ok(Ok(firewall)) = tokio::time::timeout(
                    search_deadline.saturating_duration_since(Instant::now()),
                    Firewall::from_location(client.clone(), location, local),
                )
                .await
            {
                return Ok(firewall);
            }
        }
    }
    bail!("no IPv6 firewall gateway discovered")
}
#[cfg(test)]
fn discovered_location(location: &Url, peer: IpAddr, local: Ipv6Addr) -> bool {
    discovered_location_for_gateways(location, peer, local, &[])
}
fn discovered_location_for_gateways(
    location: &Url,
    peer: IpAddr,
    local: Ipv6Addr,
    gateways: &[Ipv6Addr],
) -> bool {
    if !matches!(location.scheme(), "http" | "https")
        || !location.username().is_empty()
        || location.password().is_some()
    {
        return false;
    }
    let Some(host) = location.host_str().and_then(|h| {
        h.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<Ipv6Addr>()
            .ok()
    }) else {
        return false;
    };
    if host == local || host.is_loopback() || host.is_unspecified() || host.is_multicast() {
        return false;
    }
    if IpAddr::V6(host) == peer {
        return true;
    }
    matches!(peer, IpAddr::V6(source) if source.is_unicast_link_local()
        && host.segments()[..4] == local.segments()[..4]
        && (gateways.is_empty() || gateways.contains(&source) || gateways.contains(&host)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ssdp_descriptor_stays_on_the_responding_ipv6_interface() {
        let local = "2001:db8:1::10".parse().unwrap();
        let peer = "2001:db8:1::1".parse().unwrap();
        assert!(discovered_location(
            &Url::parse("http://[2001:db8:1::1]/root.xml").unwrap(),
            peer,
            local
        ));
        assert!(discovered_location(
            &Url::parse("http://[2001:db8:1::1]/root.xml").unwrap(),
            "fe80::1".parse().unwrap(),
            local
        ));
        for url in [
            "http://[2001:db8:2::1]/root.xml",
            "http://[2001:db8:1::10]/root.xml",
            "http://[::1]/root.xml",
            "http://example.invalid/root.xml",
            "file:///root.xml",
            "http://user:pass@[2001:db8:1::1]/root.xml",
        ] {
            assert!(!discovered_location(
                &Url::parse(url).unwrap(),
                "fe80::1".parse().unwrap(),
                local
            ));
        }
        // When default gateways are known, a non-gateway link-local peer cannot pivot
        // to another host on the /64.
        let gw: Ipv6Addr = "fe80::1".parse().unwrap();
        assert!(discovered_location_for_gateways(
            &Url::parse("http://[2001:db8:1::1]/root.xml").unwrap(),
            IpAddr::V6(gw),
            local,
            &[gw],
        ));
        assert!(!discovered_location_for_gateways(
            &Url::parse("http://[2001:db8:1::2]/root.xml").unwrap(),
            "fe80::dead".parse().unwrap(),
            local,
            &[gw],
        ));
    }
    #[tokio::test]
    async fn ipv6_soap_round_trip_renews_and_deletes_only_returned_ids() {
        use axum::{Router, extract::State, http::HeaderMap, routing::get};
        use std::sync::{Arc, Mutex};
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        async fn descriptor() -> String {
            format!(
                "<root><device><serviceList><service><serviceType>{SERVICE}</serviceType><controlURL>/firewall</controlURL></service></serviceList></device></root>"
            )
        }
        async fn handler(
            State(calls): State<Arc<Mutex<Vec<String>>>>,
            headers: HeaderMap,
            body: String,
        ) -> String {
            let action = headers["SOAPAction"]
                .to_str()
                .unwrap()
                .trim_matches('"')
                .split('#')
                .nth(1)
                .unwrap();
            calls.lock().unwrap().push(body.clone());
            let value = match action {
                "GetFirewallStatus" => {
                    "<FirewallEnabled>1</FirewallEnabled><InboundPinholeAllowed>1</InboundPinholeAllowed>"
                }
                "AddPinhole" => {
                    assert!(body.contains("<Protocol>17</Protocol>"));
                    assert!(body.contains("<LeaseTime>120</LeaseTime>"));
                    "<UniqueID>73</UniqueID>"
                }
                "DeletePinhole" => {
                    assert!(body.contains("<UniqueID>73</UniqueID>"));
                    ""
                }
                _ => panic!("unexpected action {action}"),
            };
            format!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><u:{action}Response xmlns:u=\"{SERVICE}\">{value}</u:{action}Response></s:Body></s:Envelope>"
            )
        }
        let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let url = Url::parse(&format!(
            "http://{}/root.xml",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let router = Router::new()
            .route("/root.xml", get(descriptor))
            .route("/firewall", axum::routing::post(handler))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let mut firewall = Firewall::from_location(client, url.clone(), Ipv6Addr::LOCALHOST)
            .await
            .unwrap();
        let mappings = [
            Mapping {
                protocol: Protocol::UDP,
                port: 48132,
            },
            Mapping {
                protocol: Protocol::UDP,
                port: 48133,
            },
        ];
        let first = firewall.renew(&mappings).await;
        assert_eq!(first.opened, 2);
        assert_eq!(first.mappings, mappings);
        assert!(first.error.is_none());
        let second = firewall.renew(&mappings).await;
        assert_eq!(second.opened, 2);
        assert_eq!(second.mappings, mappings);
        assert!(second.error.is_none());
        // No longer wanted (a guest link is gone): its pinhole closes now, and close has
        // nothing left to delete.
        let cleared = firewall.renew(&[]).await;
        assert_eq!(cleared.opened, 0);
        assert!(cleared.mappings.is_empty());
        assert!(cleared.error.is_none());
        assert!(firewall.leases.is_empty());
        firewall.close().await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), 7);
        assert!(calls.lock().unwrap()[5].contains("DeletePinhole"));
        server.abort();

        // One refused AddPinhole leaves the other pinhole leased and reported.
        async fn partial_handler(headers: HeaderMap, body: String) -> String {
            let action = headers["SOAPAction"]
                .to_str()
                .unwrap()
                .trim_matches('"')
                .split('#')
                .nth(1)
                .unwrap();
            let value = match action {
                "GetFirewallStatus" => {
                    "<FirewallEnabled>1</FirewallEnabled><InboundPinholeAllowed>1</InboundPinholeAllowed>"
                }
                "AddPinhole" if body.contains("<InternalPort>48132</InternalPort>") => {
                    "<UPnPError><errorCode>706</errorCode><errorDescription>Refused</errorDescription></UPnPError>"
                }
                "AddPinhole" => "<UniqueID>88</UniqueID>",
                "DeletePinhole" => "",
                _ => panic!("unexpected action {action}"),
            };
            format!(
                "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><u:{action}Response xmlns:u=\"{SERVICE}\">{value}</u:{action}Response></s:Body></s:Envelope>"
            )
        }
        let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let partial_url = Url::parse(&format!(
            "http://{}/root.xml",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let router = Router::new()
            .route("/root.xml", get(descriptor))
            .route("/firewall", axum::routing::post(partial_handler));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let mut partial_fw = Firewall::from_location(client, partial_url, Ipv6Addr::LOCALHOST)
            .await
            .unwrap();
        let outcome = partial_fw.renew(&mappings).await;
        assert_eq!(outcome.opened, 1);
        assert_eq!(outcome.mappings, [mappings[1]]);
        assert!(outcome.error.is_some());
        assert_eq!(partial_fw.leases.len(), 1);
        assert_eq!(partial_fw.leases[0].0.port, 48133);
        partial_fw.close().await.unwrap();
        server.abort();
        let foreign = format!(
            "<root><service><serviceType>{SERVICE}</serviceType><controlURL>http://example.invalid/control</controlURL></service></root>"
        );
        assert!(control_url(foreign.as_bytes(), &url).is_err());
        let other_port = format!(
            "<root><service><serviceType>{SERVICE}</serviceType><controlURL>http://[::1]:1/control</controlURL></service></root>"
        );
        assert!(control_url(other_port.as_bytes(), &url).is_err());
        let other_scheme = format!(
            "<root><service><serviceType>{SERVICE}</serviceType><controlURL>https://[::1]:{}/control</controlURL></service></root>",
            url.port().unwrap()
        );
        assert!(control_url(other_scheme.as_bytes(), &url).is_err());
    }
}
