//! STUN binding requests (RFC 5389) for the public address a NAT gives a socket, over IPv4 and
//! IPv6, and what two answers tell about the NAT's mapping.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub const COOKIE: u32 = 0x2112_a442;
pub const HEADER_BYTES: usize = 20;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const MAPPED_ADDRESS: u16 = 0x0001;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// The 20-byte binding request for `transaction`.
pub fn binding_request(transaction: &[u8; 12]) -> [u8; HEADER_BYTES] {
    let mut request = [0u8; HEADER_BYTES];
    request[..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    request[4..8].copy_from_slice(&COOKIE.to_be_bytes());
    request[8..].copy_from_slice(transaction);
    request
}

/// Whether a datagram looks like STUN: the two top bits clear and the magic cookie in place.
/// Records and DHT messages never do, so one socket carries all three.
pub fn is_stun(datagram: &[u8]) -> bool {
    datagram.len() >= HEADER_BYTES
        && datagram[0] & 0xc0 == 0
        && datagram[4..8] == COOKIE.to_be_bytes()
}

/// The transaction of a STUN message.
pub fn transaction(datagram: &[u8]) -> Option<[u8; 12]> {
    is_stun(datagram).then(|| datagram[8..20].try_into().unwrap())
}

/// The mapped address of a binding success for `transaction`, IPv4 or IPv6; XOR-MAPPED-ADDRESS
/// wins over MAPPED-ADDRESS. None for anything else.
pub fn mapped_address(response: &[u8], transaction: &[u8; 12]) -> Option<SocketAddr> {
    if !is_stun(response)
        || u16::from_be_bytes([response[0], response[1]]) != BINDING_SUCCESS
        || response[8..20] != transaction[..]
    {
        return None;
    }
    let length = u16::from_be_bytes([response[2], response[3]]) as usize;
    let attributes = response.get(HEADER_BYTES..HEADER_BYTES + length)?;
    let mut plain = None;
    let mut at = 0;
    while at + 4 <= attributes.len() {
        let kind = u16::from_be_bytes([attributes[at], attributes[at + 1]]);
        let size = u16::from_be_bytes([attributes[at + 2], attributes[at + 3]]) as usize;
        let value = attributes.get(at + 4..at + 4 + size)?;
        let xor = kind == XOR_MAPPED_ADDRESS;
        if (kind == XOR_MAPPED_ADDRESS || kind == MAPPED_ADDRESS)
            && let Some(address) = address(value, xor, transaction)
        {
            if xor {
                return Some(address);
            }
            plain = Some(address);
        }
        // Attributes are padded to four bytes.
        at += 4 + size.div_ceil(4) * 4;
    }
    plain
}

fn address(value: &[u8], xor: bool, transaction: &[u8; 12]) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let mut port = u16::from_be_bytes([value[2], value[3]]);
    let mut mask = [0u8; 16];
    mask[..4].copy_from_slice(&COOKIE.to_be_bytes());
    mask[4..].copy_from_slice(transaction);
    if xor {
        port ^= (COOKIE >> 16) as u16;
    }
    if port == 0 {
        return None;
    }
    let ip = match (value[1], value.len()) {
        (1, 8) => {
            let mut octets: [u8; 4] = value[4..8].try_into().unwrap();
            if xor {
                octets
                    .iter_mut()
                    .zip(mask)
                    .for_each(|(byte, mask)| *byte ^= mask);
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        (2, 20) => {
            let mut octets: [u8; 16] = value[4..20].try_into().unwrap();
            if xor {
                octets
                    .iter_mut()
                    .zip(mask)
                    .for_each(|(byte, mask)| *byte ^= mask);
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return None,
    };
    let mapped = crate::node::unmap_ipv4(SocketAddr::new(ip, port));
    if mapped.ip().is_unspecified() || mapped.ip().is_multicast() {
        return None;
    }
    Some(mapped)
}

/// How a NAT maps one socket's datagrams to different destinations (RFC 4787).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapping {
    /// The socket has its public address itself: no NAT on the way.
    None,
    /// The same public address and port for every destination: punchable.
    Independent,
    /// Another public port per destination (a symmetric NAT): punchable only from a peer whose
    /// own NAT doesn't filter by port, or by guessing the next port.
    Dependent,
    Unknown,
}

/// The mapping two or more STUN servers' answers for one socket show; `local` is the socket's
/// own address. The answers of one family judge it, so an IPv4 and an IPv6 answer never read
/// as a destination-dependent (symmetric) NAT: `local`'s own family, except on a dual-stack
/// socket (bound at `::`), whose IPv4 answers judge whenever there are any, since IPv4 is
/// where a NAT sits and punching happens. On an IPv4-only network those are all it gets.
/// `local` and the answers are canonicalized first, so an IPv4-mapped IPv6 address is judged
/// and compared as IPv4.
pub fn mapping(local: SocketAddr, answers: &[SocketAddr]) -> Mapping {
    let local = crate::node::unmap_ipv4(local);
    let answers: Vec<SocketAddr> = answers
        .iter()
        .copied()
        .map(crate::node::unmap_ipv4)
        .collect();
    let judged_v6 = if local.is_ipv6() && local.ip().is_unspecified() {
        !answers.iter().any(SocketAddr::is_ipv4)
    } else {
        local.is_ipv6()
    };
    let same_family: Vec<SocketAddr> = answers
        .iter()
        .filter(|answer| answer.is_ipv6() == judged_v6)
        .copied()
        .collect();
    let answers = &same_family[..];
    let Some(first) = answers.first() else {
        return Mapping::Unknown;
    };
    if answers.iter().any(|answer| answer != first) {
        return Mapping::Dependent;
    }
    if !local.ip().is_unspecified() && *first == local {
        return Mapping::None;
    }
    if answers.len() < 2 {
        return Mapping::Unknown;
    }
    Mapping::Independent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(attribute: u16, value: &[u8], transaction: &[u8; 12]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        out.extend_from_slice(&((4 + value.len().div_ceil(4) * 4) as u16).to_be_bytes());
        out.extend_from_slice(&COOKIE.to_be_bytes());
        out.extend_from_slice(transaction);
        out.extend_from_slice(&attribute.to_be_bytes());
        out.extend_from_slice(&(value.len() as u16).to_be_bytes());
        out.extend_from_slice(value);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    #[test]
    fn the_request_is_a_binding_with_the_cookie() {
        let request = binding_request(&[9; 12]);
        assert_eq!(&request[..4], &[0, 1, 0, 0]);
        assert!(is_stun(&request));
        assert_eq!(transaction(&request), Some([9; 12]));
    }

    #[test]
    fn xor_mapped_ipv4_and_ipv6_decode() {
        let transaction = [3; 12];
        // RFC 5769 2.2: 192.0.2.1:32853 as XOR-MAPPED-ADDRESS.
        let v4 = response(
            XOR_MAPPED_ADDRESS,
            &[0, 1, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43],
            &transaction,
        );
        assert_eq!(
            mapped_address(&v4, &transaction),
            Some("192.0.2.1:32853".parse().unwrap())
        );
        // RFC 5769 2.3's address, masked with the cookie and this transaction.
        let wanted: Ipv6Addr = "2001:db8:1234:5678:11:2233:4455:6677".parse().unwrap();
        let mut value = vec![0, 2, 0xa1, 0x47];
        let mut mask = COOKIE.to_be_bytes().to_vec();
        mask.extend_from_slice(&transaction);
        value.extend(wanted.octets().iter().zip(&mask).map(|(a, b)| a ^ b));
        let v6 = response(XOR_MAPPED_ADDRESS, &value, &transaction);
        assert_eq!(
            mapped_address(&v6, &transaction),
            Some(SocketAddr::new(wanted.into(), 32853))
        );
    }

    #[test]
    fn plain_mapped_address_is_the_fallback_and_other_transactions_are_ignored() {
        let transaction = [4; 12];
        let plain = response(
            MAPPED_ADDRESS,
            &[0, 1, 0x1f, 0x90, 203, 0, 113, 5],
            &transaction,
        );
        assert_eq!(
            mapped_address(&plain, &transaction),
            Some("203.0.113.5:8080".parse().unwrap())
        );
        assert_eq!(mapped_address(&plain, &[5; 12]), None);
        assert_eq!(mapped_address(&plain[..19], &transaction), None);
        // An attribute running past the message is not read.
        let mut cut = plain.clone();
        cut[3] = 64;
        assert_eq!(mapped_address(&cut, &transaction), None);
    }

    #[test]
    fn two_answers_classify_the_mapping() {
        let local: SocketAddr = "192.168.1.5:50000".parse().unwrap();
        let a: SocketAddr = "203.0.113.5:40000".parse().unwrap();
        let b: SocketAddr = "203.0.113.5:40001".parse().unwrap();
        assert_eq!(mapping(local, &[a, a]), Mapping::Independent);
        assert_eq!(mapping(local, &[a, b]), Mapping::Dependent);
        assert_eq!(mapping(local, &[a]), Mapping::Unknown);
        assert_eq!(mapping(a, &[a, a]), Mapping::None);
        assert_eq!(mapping(local, &[]), Mapping::Unknown);
    }

    /// A dual-stack socket (`[::]`) on an IPv4-only network gets only IPv4 answers: they
    /// judge its mapping. With both families, IPv4 judges and the two are never mixed, so
    /// one IPv4 answer with IPv6 answers beside it is still unknown.
    #[test]
    fn a_dual_stack_socket_is_judged_by_its_ipv4_answers() {
        let local: SocketAddr = "[::]:50000".parse().unwrap();
        let a: SocketAddr = "203.0.113.5:40000".parse().unwrap();
        let b: SocketAddr = "203.0.113.5:40001".parse().unwrap();
        let mapped: SocketAddr = "[::ffff:203.0.113.5]:40000".parse().unwrap();
        let v6: SocketAddr = "[2001:db8::5]:50000".parse().unwrap();
        let v6_other: SocketAddr = "[2001:db8::5]:50001".parse().unwrap();
        assert_eq!(mapping(local, &[a, a]), Mapping::Independent);
        assert_eq!(mapping(local, &[a, b]), Mapping::Dependent);
        assert_eq!(mapping(local, &[a, v6, a, v6]), Mapping::Independent);
        assert_eq!(mapping(local, &[a, v6, a, v6_other]), Mapping::Independent);
        assert_eq!(mapping(local, &[a, v6, v6]), Mapping::Unknown);
        assert_eq!(mapping(local, &[v6, v6]), Mapping::Independent);
        assert_eq!(mapping(local, &[v6, v6_other]), Mapping::Dependent);
        assert_eq!(mapping(local, &[a]), Mapping::Unknown);
        assert_eq!(mapping(local, &[mapped, mapped]), Mapping::Independent);
        assert_eq!(
            mapping(local, &[mapped, v6, v6]),
            Mapping::Unknown,
            "a mapped answer counts as IPv4"
        );

        // A mapped local address is judged and compared as its IPv4 form, with IPv4 or
        // mapped answers.
        let mapped_local: SocketAddr = "[::ffff:203.0.113.5]:40000".parse().unwrap();
        let other: SocketAddr = "198.51.100.7:40000".parse().unwrap();
        assert_eq!(mapping(mapped_local, &[a, a]), Mapping::None);
        assert_eq!(mapping(mapped_local, &[mapped, mapped]), Mapping::None);
        assert_eq!(mapping(mapped_local, &[a, mapped]), Mapping::None);
        assert_eq!(mapping(mapped_local, &[a]), Mapping::None);
        assert_eq!(mapping(mapped_local, &[a, b]), Mapping::Dependent);
        assert_eq!(mapping(mapped_local, &[other]), Mapping::Unknown);
        assert_eq!(mapping(mapped_local, &[other, other]), Mapping::Independent);
        assert_eq!(mapping(mapped_local, &[v6, v6]), Mapping::Unknown);
    }

    #[test]
    fn mapped_address_rejects_invalid_and_unmaps_ipv4_mapped_v6() {
        let tx = [7; 12];
        // Port 0 rejected.
        let zero_port = response(MAPPED_ADDRESS, &[0, 1, 0, 0, 203, 0, 113, 5], &tx);
        assert_eq!(mapped_address(&zero_port, &tx), None);
        // Unspecified IPv4 rejected.
        let unspec_v4 = response(MAPPED_ADDRESS, &[0, 1, 0x1f, 0x90, 0, 0, 0, 0], &tx);
        assert_eq!(mapped_address(&unspec_v4, &tx), None);
        // Multicast IPv4 rejected.
        let mcast_v4 = response(MAPPED_ADDRESS, &[0, 1, 0x1f, 0x90, 224, 0, 0, 1], &tx);
        assert_eq!(mapped_address(&mcast_v4, &tx), None);
        // Unspecified and multicast IPv6 rejected.
        let mut unspec_v6 = vec![0, 2, 0x1f, 0x90];
        unspec_v6.extend_from_slice(&Ipv6Addr::UNSPECIFIED.octets());
        assert_eq!(
            mapped_address(&response(MAPPED_ADDRESS, &unspec_v6, &tx), &tx),
            None
        );
        let mut mcast_v6 = vec![0, 2, 0x1f, 0x90];
        mcast_v6.extend_from_slice(&"ff02::1".parse::<Ipv6Addr>().unwrap().octets());
        assert_eq!(
            mapped_address(&response(MAPPED_ADDRESS, &mcast_v6, &tx), &tx),
            None
        );
        // IPv4-mapped IPv6 canonicalizes to IPv4.
        let mut mapped_v6 = vec![0, 2, 0x1f, 0x90];
        mapped_v6.extend_from_slice(&Ipv4Addr::new(203, 0, 113, 5).to_ipv6_mapped().octets());
        assert_eq!(
            mapped_address(&response(MAPPED_ADDRESS, &mapped_v6, &tx), &tx),
            Some("203.0.113.5:8080".parse().unwrap())
        );
    }
}
