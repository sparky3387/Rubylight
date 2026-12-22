//! Unit tests for internet play NAT diagnostics and guest reachability.

use super::*;

#[test]
fn only_public_ipv4_counts_as_external() {
    assert!(public_ipv4("203.0.113.5".parse().unwrap()));
    assert!(!public_ipv4("192.168.1.1".parse().unwrap()));
    assert!(!public_ipv4("100.72.0.1".parse().unwrap()));
    assert!(!public_ipv4("2001:db8::1".parse().unwrap()));
}

#[test]
fn notes_name_carrier_grade_and_double_nat() {
    let cgnat = MappingStatus {
        external_ipv4: Some("100.72.0.1".parse().unwrap()),
        ..Default::default()
    };
    let found = notes(&cgnat, &[], Nat::Cone);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("carrier-grade NAT"));

    let double = MappingStatus {
        external_ipv4: Some("203.0.113.5".parse().unwrap()),
        ..Default::default()
    };
    let found = notes(
        &double,
        &["198.51.100.7:40000".parse().unwrap()],
        Nat::Symmetric,
    );
    assert_eq!(found.len(), 2);
    assert!(found[0].contains("another router or NAT"));
    assert!(found[1].contains("symmetric NAT"));

    assert!(notes(&double, &["203.0.113.5:40000".parse().unwrap()], Nat::Cone).is_empty());
}

#[test]
fn a_private_router_address_names_what_is_in_front_of_it() {
    let router_note = |address: &str| {
        let mapping = MappingStatus {
            external_ipv4: Some(address.parse().unwrap()),
            ..Default::default()
        };
        notes(&mapping, &[], Nat::Cone)
    };
    for address in ["192.168.1.1", "172.20.0.1"] {
        let found = router_note(address);
        assert_eq!(found.len(), 1, "{address}: {found:?}");
        assert!(
            found[0].contains("another router or modem is in front of this one"),
            "{address}: {found:?}"
        );
        assert!(
            found[0].contains("forward the ports there too, or put it in bridge mode"),
            "{address}: {found:?}"
        );
        assert!(
            !found[0].contains("carrier-grade NAT"),
            "{address}: {found:?}"
        );
    }
    // 10/8 is used at home and by providers behind another NAT: the note names either.
    let found = router_note("10.1.2.3");
    assert!(found[0].contains("carrier-grade NAT"), "{found:?}");
    assert!(found[0].contains("another router or modem"), "{found:?}");
    // 100.64/10 is the provider's shared address, never another router.
    let found = router_note("100.72.0.1");
    assert!(found[0].contains("carrier-grade NAT"), "{found:?}");
    assert!(!found[0].contains("another router"), "{found:?}");

    // The guest link's note says the same, and stays off the address.
    let behind = MappingStatus {
        runs: true,
        method: Some("UPnP".into()),
        external_ipv4: Some("192.168.1.1".parse().unwrap()),
        guest_mapped: guest_ports(|port| port),
        ..Default::default()
    };
    let reach = guest_reach_of(&behind, &host(0, None, &[]));
    assert_eq!(reach.address, None);
    assert!(
        reach.notes[0].contains("forward the ports there too, or put it in bridge mode"),
        "{:?}",
        reach.notes
    );
}

fn guest_ports(external: impl Fn(u16) -> u16) -> Vec<PortState> {
    [
        ("TCP", 47991),
        ("UDP", 8002),
        ("UDP", 8003),
        ("UDP", 8004),
        ("UDP", 8005),
    ]
    .into_iter()
    .map(|(protocol, port)| PortState {
        protocol: protocol.into(),
        port,
        external: Some(external(port)),
        reason: None,
    })
    .collect()
}

fn host(requested: u64, public: Option<&str>, stun: &[&str]) -> GuestHost {
    GuestHost {
        requested,
        public_ipv4: public.map(|ip| ip.parse().unwrap()),
        guest_port: 47991,
        stun: stun.iter().map(|ip| ip.parse().unwrap()).collect(),
        internet_play: !stun.is_empty(),
        ipv6_listening: false,
        guest_join: "off".to_owned(),
    }
}

#[test]
fn a_guest_link_takes_the_public_address_only_when_every_guest_port_is_mapped() {
    let public: IpAddr = "203.0.113.5".parse().unwrap();
    let mapped = MappingStatus {
        runs: true,
        method: Some("UPnP".into()),
        external_ipv4: Some(public),
        guest_mapped: guest_ports(|port| port),
        guest_round: 3,
        ..Default::default()
    };
    let reach = guest_reach_of(&mapped, &host(3, Some("203.0.113.5"), &[]));
    assert_eq!(reach.address.as_deref(), Some("203.0.113.5:47991"));
    assert!(!reach.checking);
    assert_eq!(reach.ports.len(), 5);
    assert!(reach.notes.is_empty(), "{:?}", reach.notes);
    // A paired friend joins as a guest unless When another device joins the running game
    // is off; another value reads as off.
    let mut letting = host(3, Some("203.0.113.5"), &[]);
    letting.guest_join = "allow".to_owned();
    assert_eq!(guest_reach_of(&mapped, &letting).guest_join, "allow");
    letting.guest_join = "sometimes".to_owned();
    assert_eq!(guest_reach_of(&mapped, &letting).guest_join, "off");
    // STUN agreeing with the router changes nothing.
    let agreed = guest_reach_of(
        &mapped,
        &host(3, Some("203.0.113.5"), &["203.0.113.5:40000"]),
    );
    assert_eq!(agreed.address, reach.address);
    assert!(agreed.internet_play);
    // Until the task has asked the router for the latest request, the dialog waits.
    assert!(guest_reach_of(&mapped, &host(4, Some("203.0.113.5"), &[])).checking);
    // A task that does not run never answers: no waiting for it.
    let idle = MappingStatus {
        runs: false,
        ..Default::default()
    };
    assert!(!guest_reach_of(&idle, &host(4, None, &[])).checking);

    // One media port refused: no link at the public address.
    let mut partly = mapped.clone();
    let refused = partly.guest_mapped.pop().unwrap();
    partly.guest_failed.push(PortState {
        external: None,
        reason: Some("the router is out of mappings".into()),
        ..refused
    });
    let reach = guest_reach_of(&partly, &host(3, Some("203.0.113.5"), &[]));
    assert_eq!(reach.address, None);
    assert_eq!(reach.ports.len(), 5);

    // Other port numbers can't be used, and say so.
    let renumbered = MappingStatus {
        guest_mapped: guest_ports(|port| port + 10_000),
        ..mapped.clone()
    };
    let reach = guest_reach_of(&renumbered, &host(3, Some("203.0.113.5"), &[]));
    assert_eq!(reach.address, None);
    assert!(reach.notes[0].contains("other port numbers"));

    // A router that does not say its address: no guess from STUN.
    let silent = MappingStatus {
        external_ipv4: None,
        ..mapped
    };
    let reach = guest_reach_of(&silent, &host(3, Some("198.51.100.7"), &["198.51.100.7:1"]));
    assert_eq!(reach.address, None);
    assert!(reach.notes[0].contains("did not say its internet address"));
}

#[test]
fn a_guest_link_behind_carrier_grade_nat_falls_back_to_ipv6_or_nothing() {
    let cgnat = MappingStatus {
        runs: true,
        method: Some("UPnP".into()),
        external_ipv4: Some("100.72.0.1".parse().unwrap()),
        guest_mapped: guest_ports(|port| port),
        ..Default::default()
    };
    // With Play over the internet on, STUN sees the provider's public address: the
    // forwarded ports on the home router are still out of reach.
    let reach = guest_reach_of(
        &cgnat,
        &host(0, Some("198.51.100.7"), &["198.51.100.7:40000"]),
    );
    assert_eq!(reach.address, None);
    assert!(
        reach.notes[0].contains("carrier-grade NAT"),
        "{:?}",
        reach.notes
    );
    assert_eq!(reach.public_ipv4, Some("198.51.100.7".parse().unwrap()));

    let with_ipv6 = MappingStatus {
        guest_ipv6: Some("2001:db8::7".parse().unwrap()),
        ..cgnat
    };
    let reach = guest_reach_of(&with_ipv6, &host(0, None, &[]));
    assert_eq!(reach.address.as_deref(), Some("[2001:db8::7]:47991"));

    // Another NAT in front of a router with a public address: nothing at IPv4.
    let double = MappingStatus {
        runs: true,
        external_ipv4: Some("203.0.113.5".parse().unwrap()),
        guest_mapped: guest_ports(|port| port),
        ..Default::default()
    };
    let reach = guest_reach_of(
        &double,
        &host(0, Some("203.0.113.5"), &["198.51.100.7:40000"]),
    );
    assert_eq!(reach.address, None);
    assert!(reach.notes[0].contains("another router or NAT"));
    assert!(reach.internet_play);
}

#[test]
fn device_ids_ignore_surrounding_whitespace() {
    assert_eq!(device_id("cert\n"), device_id("cert"));
    assert_ne!(device_id("a"), device_id("b"));
    assert_eq!(parse_secret(&Value::String("00".repeat(32))), Some([0; 32]));
    assert_eq!(parse_secret(&Value::String("00".repeat(31))), None);
}

mod lan_priority_tests {
    use super::super::*;

    #[test]
    fn lan_ipv4_prioritizes_rfc1918_lan_before_virtual_cgnat_and_public() {
        let chosen = prioritize_lan_ipv4([
            ("Tailscale".into(), Ipv4Addr::new(100, 100, 1, 5)),
            ("vEthernet (WSL)".into(), Ipv4Addr::new(172, 24, 0, 1)),
            ("DockerNAT".into(), Ipv4Addr::new(10, 0, 75, 1)),
            ("WAN".into(), Ipv4Addr::new(203, 0, 113, 10)),
            ("Loopback".into(), Ipv4Addr::LOCALHOST),
            ("LinkLocal".into(), Ipv4Addr::new(169, 254, 10, 2)),
            ("Ethernet".into(), Ipv4Addr::new(192, 168, 1, 42)),
            ("Wi-Fi".into(), Ipv4Addr::new(192, 168, 1, 43)),
        ]);
        assert_eq!(
            chosen,
            vec![
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(192, 168, 1, 43),
                Ipv4Addr::new(172, 24, 0, 1),
                Ipv4Addr::new(10, 0, 75, 1),
            ]
        );
    }

    #[test]
    fn invite_ipv6_skips_teredo_6to4_tunnels_and_documentation_addresses() {
        let chosen = prioritize_ipv6([
            (
                "Teredo Tunneling Pseudo-Interface".into(),
                "2001:0:4136:e378:8000:63bf:3fff:fdd2".parse().unwrap(),
            ),
            ("6to4 Adapter".into(), "2002:cb00:7105::1".parse().unwrap()),
            (
                "Wintun Tunnel".into(),
                "2606:4700:4700::1111".parse().unwrap(),
            ),
            ("Ethernet".into(), "2001:db8::1".parse().unwrap()),
            ("Ethernet".into(), "2606:4700:4700::2222".parse().unwrap()),
            ("Wi-Fi".into(), "2606:4700:4700::3333".parse().unwrap()),
            ("Ethernet".into(), "2606:4700:4700::2222".parse().unwrap()),
        ]);
        assert_eq!(chosen, vec!["2606:4700:4700::2222", "2606:4700:4700::3333"]);
        // The tunnel names the IPv4 ranking used to miss are virtual/VPN now.
        for name in [
            "TAP-Windows Adapter V9",
            "Wintun Userspace Tunnel",
            "CloudflareWARP Interface",
            "OpenVPN Data Channel Offload",
        ] {
            assert!(is_virtual_or_vpn_interface(name), "{name}");
        }
        assert!(!is_virtual_or_vpn_interface("Ethernet"));
        assert!(!is_virtual_or_vpn_interface("Wi-Fi"));
    }

    #[test]
    fn outer_routes_follow_connect_roam_and_disconnect_without_status() {
        use std::sync::atomic::AtomicU64;

        /// A stand-in rendezvous whose tunnel snapshot the test moves through connect,
        /// roam and disconnect; it has no `status()` to fall back on.
        #[derive(Default)]
        struct FakeOuter {
            inner: Mutex<Option<IpAddr>>,
            outer: Mutex<Option<SocketAddr>>,
            revision: AtomicU64,
        }

        impl FakeOuter {
            fn connect(&self, inner: IpAddr, outer: &str) {
                *self.inner.lock().unwrap() = Some(inner.to_canonical());
                *self.outer.lock().unwrap() = Some(outer.parse().unwrap());
                self.revision.fetch_add(1, Ordering::AcqRel);
            }

            fn disconnect(&self) {
                *self.outer.lock().unwrap() = None;
                self.revision.fetch_add(1, Ordering::AcqRel);
            }
        }

        impl OuterRoutes for FakeOuter {
            fn outer_peer(&self, inner: IpAddr) -> Option<SocketAddr> {
                if *self.inner.lock().unwrap() != Some(inner.to_canonical()) {
                    return None;
                }
                *self.outer.lock().unwrap()
            }

            fn outer_family(&self, inner: IpAddr) -> Option<bool> {
                self.outer_peer(inner)
                    .map(|outer| outer.ip().to_canonical().is_ipv6())
            }

            fn revision(&self) -> u64 {
                self.revision.load(Ordering::Acquire)
            }
        }

        let routes = FakeOuter::default();
        let tunnel: IpAddr = "127.77.10.20".parse().unwrap();
        let client_loopback: IpAddr = "127.78.10.20".parse().unwrap();
        let lan: IpAddr = "192.168.1.50".parse().unwrap();

        // Nothing connected yet: no outer endpoint. A tunnel-range peer reserves IPv6
        // headers only when the rendezvous socket can carry them; a LAN peer never does.
        assert_eq!(outer_endpoint_of(&routes, tunnel), None);
        assert!(!outer_ipv6_of(&routes, tunnel, false));
        assert!(outer_ipv6_of(&routes, tunnel, true));
        assert_eq!(outer_endpoint_of(&routes, lan), None);
        assert!(!outer_ipv6_of(&routes, lan, true));

        // Connect to an IPv4 outer path: IPv4 headers, whichever loopback the services see.
        routes.connect(tunnel, "198.51.100.2:50000");
        assert_eq!(
            outer_endpoint_of(&routes, tunnel),
            Some("198.51.100.2:50000".parse().unwrap())
        );
        assert!(!outer_ipv6_of(&routes, tunnel, false));
        assert!(!outer_ipv6_of(&routes, tunnel, true));
        assert_eq!(routes.revision(), 1);
        // Another device's inner address is not answered by this tunnel.
        assert_eq!(outer_endpoint_of(&routes, client_loopback), None);

        // Roam to an IPv6 outer path behind the same inner IPv4 address.
        routes.connect(tunnel, "[2001:db8::1]:50000");
        assert_eq!(
            outer_endpoint_of(&routes, tunnel),
            Some("[2001:db8::1]:50000".parse().unwrap())
        );
        assert!(outer_ipv6_of(&routes, tunnel, false));
        assert_eq!(routes.revision(), 2);

        // Disconnect behind the unchanged inner address: no outer endpoint, and only the
        // socket's own capability may reserve IPv6 headers again.
        routes.disconnect();
        assert_eq!(outer_endpoint_of(&routes, tunnel), None);
        assert!(!outer_ipv6_of(&routes, tunnel, false));
        assert!(outer_ipv6_of(&routes, tunnel, true));
        assert_eq!(routes.revision(), 3);
    }

    #[test]
    fn lan_and_direct_peers_answer_without_the_rendezvous_service_lock() {
        let lan: IpAddr = "192.168.1.50".parse().unwrap();
        let mapped: IpAddr = "::ffff:192.168.1.50".parse().unwrap();
        let direct_v6: IpAddr = "2001:db8::9".parse().unwrap();
        let _held = SERVICE.write().unwrap();
        assert_eq!(peer_outer_endpoint(lan), None);
        assert_eq!(peer_outer_endpoint(mapped), None);
        assert_eq!(peer_outer_endpoint(direct_v6), None);
        assert!(!peer_outer_is_ipv6(lan));
        assert!(!peer_outer_is_ipv6(mapped));
        assert!(peer_outer_is_ipv6(direct_v6));
        let _ = has_ipv6_socket();
    }

    #[test]
    fn outer_routes_cover_registered_shared_address_tunnels() {
        // Shared-address (bind_address) mode: the tunnel reaches the services from
        // this PC's own address with an ephemeral port, so the lookup is by IP.
        struct Tunnel(IpAddr);

        impl OuterRoutes for Tunnel {
            fn outer_peer(&self, inner: IpAddr) -> Option<SocketAddr> {
                (inner.to_canonical() == self.0).then(|| "[2001:db8::7]:50000".parse().unwrap())
            }

            fn outer_family(&self, inner: IpAddr) -> Option<bool> {
                self.outer_peer(inner).map(|_| true)
            }

            fn revision(&self) -> u64 {
                1
            }
        }

        let shared: IpAddr = "203.0.113.77".parse().unwrap();
        let routes = Tunnel(shared);
        let mark = traverse::peers::register(SocketAddr::new(shared, 50_011), "phone");
        assert_eq!(
            outer_endpoint_of(&routes, shared),
            Some("[2001:db8::7]:50000".parse().unwrap())
        );
        assert!(outer_ipv6_of(&routes, shared, false));
        assert_eq!(
            peer_outer_endpoint(shared),
            None,
            "no rendezvous runs in a unit test"
        );
        assert_eq!(
            outer_route_revision(),
            0,
            "no rendezvous runs in a unit test"
        );
        drop(mark);
        // Unregistered, the same address is an ordinary LAN peer again.
        assert_eq!(outer_endpoint_of(&routes, shared), None);
        assert!(!outer_ipv6_of(&routes, shared, true));
    }
}
