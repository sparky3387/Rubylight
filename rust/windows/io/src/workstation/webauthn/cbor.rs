//! Strict, bounded MS-RDPEWA CBOR subset. Only CTAP command bytes leave
//! the owner. Never copy the RPC envelope, HWND, transaction or client JSON.
use super::{CANCELLED, Id, MAX_DATA};
use std::collections::BTreeMap;

pub(super) enum Rpc {
    Query(u32),
    Cancel(Id),
    Begin {
        cancellation: Id,
        timeout: u32,
        ctap: Vec<u8>,
    },
}

// Definite lengths and shortest encodings only. No tags, floats, indefinite
// strings, duplicate keys, arbitrary recursion or attacker-sized allocations.
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn head(&mut self) -> Option<(u8, u64)> {
        let b = self.take(1)?[0];
        let value = match b & 31 {
            n @ 0..=23 => n.into(),
            n @ 24..=27 => {
                let v = self
                    .take(1 << (n - 24))?
                    .iter()
                    .fold(0u64, |v, b| v << 8 | u64::from(*b));
                if v < [24, 256, 65536, 1 << 32][usize::from(n - 24)] {
                    return None;
                }
                v
            }
            _ => return None,
        };
        Some((b >> 5, value))
    }
    fn value(&mut self, depth: u8) -> Option<&'a [u8]> {
        let start = self.0;
        let (major, n) = self.head()?;
        match major {
            0 | 1 => (),
            2 => {
                self.take(n.try_into().ok()?)?;
            }
            3 => {
                std::str::from_utf8(self.take(n.try_into().ok()?)?).ok()?;
            }
            4 | 5 if depth < 8 && n <= 128 => {
                let mut keys = std::collections::BTreeSet::new();
                for _ in 0..n {
                    if major == 5 {
                        let k = self.value(depth + 1)?;
                        if !matches!(k[0] >> 5, 0 | 1 | 3) || !keys.insert(k) {
                            return None;
                        }
                    }
                    self.value(depth + 1)?;
                }
            }
            7 if matches!(n, 20..=22) => (),
            _ => return None,
        }
        Some(&start[..start.len() - self.0.len()])
    }
}
fn scalar(data: &[u8], major: u8) -> Option<u32> {
    let mut r = Reader(data);
    let (kind, n) = r.head()?;
    (major == kind && r.0.is_empty()).then_some(n.try_into().ok()?)
}
fn content(data: &[u8], major: u8) -> Option<&[u8]> {
    let mut r = Reader(data);
    let (kind, n) = r.head()?;
    (major == kind && n == r.0.len() as u64).then_some(r.0)
}
fn text(data: &[u8]) -> Option<&str> {
    std::str::from_utf8(content(data, 3)?).ok()
}
fn map<'a, K: Ord>(
    data: &'a [u8],
    key: impl Fn(&'a [u8]) -> Option<K>,
) -> Option<BTreeMap<K, &'a [u8]>> {
    let mut r = Reader(data);
    let (5, n) = r.head()? else { return None };
    if n > 64 {
        return None;
    }
    let mut entries = BTreeMap::new();
    for _ in 0..n {
        if entries.insert(key(r.value(1)?)?, r.value(1)?).is_some() {
            return None;
        }
    }
    r.0.is_empty().then_some(entries)
}
fn uint(data: &[u8]) -> Option<u32> {
    scalar(data, 0)
}
fn guid(data: &[u8]) -> Option<Id> {
    let id = content(data, 2)?.try_into().ok()?;
    (id != [0; 16]).then_some(id)
}
pub(super) fn parse(data: &[u8]) -> Option<Rpc> {
    if data.len() > 65_536 {
        return None;
    }
    let fields = map(data, text)?;
    match uint(fields.get("command")?)? {
        6 => Some(Rpc::Query(0)), // No local platform authenticator.
        8 => Some(Rpc::Query(3)),
        7 => Some(Rpc::Cancel(guid(fields.get("request")?)?)),
        5 => {
            let params = map(fields.get("webAuthNPara")?, text)?;
            let cancellation = guid(params.get("cancellationId")?)?;
            let timeout = match uint(fields.get("timeout")?)? {
                0 => 120_000,
                n => n.min(120_000),
            };
            let request = content(fields.get("request")?, 2)?;
            let (ctap, _) = sanitize(request)?;
            Some(Rpc::Begin {
                cancellation,
                timeout,
                ctap,
            })
        }
        _ => None,
    }
}

// Permit just the interoperable CTAP2 fields. In particular, do not tunnel
// platform-specific extensions or PIN/UV tokens. Registration retains the
// opaque user handle, never account labels or icon URLs.
pub(super) fn sanitize(input: &[u8]) -> Option<(Vec<u8>, String)> {
    if input.len() > MAX_DATA {
        return None;
    }
    let (&command, body) = input.split_first()?;
    let fields = map(body, uint)?;
    let (rp, hash, credentials, options) = match command {
        1 => (map(fields.get(&2)?, text)?.get("id").copied()?, 1, 5, 7),
        2 => (*fields.get(&1)?, 2, 3, 5),
        _ => return None,
    };
    let id = text(rp)?;
    if id.is_empty()
        || id.len() > 255
        || !id.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    if content(fields.get(&hash)?, 2)?.len() != 32 {
        return None;
    }
    if command == 1 && (!fields.contains_key(&3) || !fields.contains_key(&4)) {
        return None;
    }
    let mut out = vec![command, 0xa0 + u8::try_from(fields.len()).ok()?];
    for (key, value) in fields {
        out.push(u8::try_from(key).ok()?);
        match key {
            2 if command == 1 => {
                out.extend(b"\xa1\x62id");
                out.extend(rp);
            }
            1 | 2 => out.extend(value),
            3 if command == 1 => {
                let user = map(value, text)?;
                let handle = *user.get("id")?;
                if !(1..=64).contains(&content(handle, 2)?.len()) {
                    return None;
                }
                out.extend(b"\xa1\x62id");
                out.extend(handle);
            }
            k if k == credentials => {
                let mut list = Reader(value);
                let (4, count) = list.head()? else {
                    return None;
                };
                if count == 0 || count > 128 {
                    return None;
                }
                match count {
                    1..=23 => out.push(0x80 + count as u8),
                    _ => out.extend([0x98, count as u8]),
                }
                for _ in 0..count {
                    let item = map(list.value(1)?, text)?;
                    let id = *item.get("id")?;
                    if text(item.get("type")?)? != "public-key" || content(id, 2)?.is_empty() {
                        return None;
                    }
                    let transports = match (item.len(), item.get("transports").copied()) {
                        (2, None) => None,
                        (3, Some(raw)) => {
                            let mut t_list = Reader(raw);
                            let (4, t_count) = t_list.head()? else {
                                return None;
                            };
                            if t_count > 16 {
                                return None;
                            }
                            for _ in 0..t_count {
                                let name = text(t_list.value(2)?)?;
                                if name.is_empty()
                                    || name.len() > 32
                                    || !name.bytes().all(|b| {
                                        b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
                                    })
                                {
                                    return None;
                                }
                            }
                            if !t_list.0.is_empty() {
                                return None;
                            }
                            Some(raw)
                        }
                        _ => return None,
                    };
                    if let Some(transports) = transports {
                        out.extend(b"\xa3\x62id");
                        out.extend(id);
                        out.extend(b"\x64type\x6apublic-key\x6atransports");
                        out.extend(transports);
                    } else {
                        out.extend(b"\xa2\x62id");
                        out.extend(id);
                        out.extend(b"\x64type\x6apublic-key");
                    }
                }
                if !list.0.is_empty() {
                    return None;
                }
            }
            4 if command == 1 => {
                let mut list = Reader(value);
                let (4, count) = list.head()? else {
                    return None;
                };
                if count == 0 || count > 128 {
                    return None;
                }
                for _ in 0..count {
                    let item = map(list.value(1)?, text)?;
                    if item.len() != 2
                        || text(item.get("type")?)? != "public-key"
                        || !matches!(item.get("alg")?.first()? >> 5, 0 | 1)
                    {
                        return None;
                    }
                }
                if !list.0.is_empty() {
                    return None;
                }
                out.extend(value);
            }
            k if k == options => {
                for (name, flag) in map(value, text)? {
                    if !matches!(name, "up" | "uv" | "rk") || !matches!(flag, [0xf4] | [0xf5]) {
                        return None;
                    }
                }
                out.extend(value);
            }
            _ => return None,
        }
    }
    Some((out, id.to_owned()))
}

pub(super) fn reply(status: u32, data: &[u8]) -> Vec<u8> {
    // Reserve the pipe opcode, binding nonce and ceremony ID, then the
    // fixed RPC fields, the largest byte-string header and CTAP status.
    const FIELDS: &[u8] = b"\0\0\0\0\xa3\x6adeviceInfo\xa0\x66status\x00\x68response";
    const LIMIT: usize = 65_536 - (1 + 16 + 16) - FIELDS.len() - 3 - 1;
    let body = data.strip_prefix(&[0]).unwrap_or(data);
    if status != 0 || body.len() > LIMIT || map(body, uint).is_none_or(|m| m.is_empty()) {
        return CANCELLED.to_le_bytes().to_vec();
    }
    // MS-RDPEWA 2.2.2.1: HRESULT, RPC map and a CTAP success byte
    // followed by the remote authenticator's response map.
    let mut out = FIELDS.to_vec();
    let len = body.len() + 1;
    match len {
        0..=23 => out.push(0x40 + len as u8),
        24..=255 => out.extend([0x58, len as u8]),
        _ => {
            out.push(0x59);
            out.extend((len as u16).to_be_bytes());
        }
    }
    out.push(0);
    out.extend(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assertion() -> Vec<u8> {
        let mut bytes = b"\x02\xa2\x01\x6dgate0.invalid\x02\x58\x20".to_vec();
        bytes.extend([5; 32]);
        bytes
    }
    fn envelope() -> Vec<u8> {
        let mut bytes = b"\xa5\x67command\x05\x67timeout\x19\x09\xc4\x6dtransactionId\x50".to_vec();
        bytes.extend([1; 16]);
        bytes.extend(b"\x6cwebAuthNPara\xa2\x63wnd\x1a\xf1\xf2\xf3\xf4\x6ecancellationId\x50");
        bytes.extend([2; 16]);
        bytes.extend(b"\x67request\x58");
        bytes.push(assertion().len() as u8);
        bytes.extend(assertion());
        bytes
    }
    #[test]
    fn only_the_command_survives_and_cancel_uses_the_nested_guid() {
        let bytes = envelope();
        let Some(Rpc::Begin {
            cancellation,
            timeout,
            ctap,
        }) = parse(&bytes)
        else {
            panic!("request")
        };
        assert_eq!(ctap, assertion());
        assert_eq!(timeout, 2500);
        assert_eq!(cancellation, [2; 16]);
        let mut cancel = b"\xa2\x67command\x07\x67request\x50".to_vec();
        cancel.extend(cancellation);
        assert!(matches!(parse(&cancel),Some(Rpc::Cancel(id)) if id==cancellation));
        for n in 0..bytes.len() {
            assert!(parse(&bytes[..n]).is_none());
        }
        let mut missing = bytes;
        let start = missing.windows(16).position(|w| w == [2; 16]).unwrap();
        missing[start..start + 16].fill(0);
        assert!(parse(&missing).is_none());
    }
    #[test]
    fn registration_drops_account_and_rp_labels() {
        let mut make = b"\x01\xa4\x01\x58\x20".to_vec();
        make.extend([3; 32]);
        make.extend(b"\x02\xa2\x62id\x6dgate0.invalid\x64name\x66secret\x03\xa2\x62id\x41\x45\x64name\x66secret\x04\x81\xa2\x63alg\x26\x64type\x6apublic-key");
        let (clean, rp) = sanitize(&make).unwrap();
        assert_eq!(rp, "gate0.invalid");
        assert!(!clean.windows(6).any(|w| w == b"secret"));
        assert_eq!(sanitize(&clean).unwrap().0, clean);
    }
    #[test]
    fn oversized_signatures_fail_closed_in_a_single_pipe_message() {
        let mut data = vec![0xa1, 1, 0x59, 0xff, 0xc0];
        data.resize(0xffc0 + 5, 0x45);
        assert!(map(&data, uint).is_some());
        assert_eq!(reply(0, &data), CANCELLED.to_le_bytes());
    }
    #[test]
    fn reject_duplicates_nonminimal_lengths_hidden_extensions_and_trailing_bytes() {
        for suffix in [
            &b"\x01\x61x"[..],
            b"\x04\xa1\x63wnd\x01",
            b"\x05\xa1\x63wnd\xf5",
            b"\x05\xbf\xff",
            b"\x18\x05\xa0",
        ] {
            let mut raw = assertion();
            raw[1] += 1;
            raw.extend(suffix);
            assert!(sanitize(&raw).is_none());
        }
        let mut raw = envelope();
        raw.push(0);
        assert!(parse(&raw).is_none());
        assert!(parse(&vec![0; 65537]).is_none());
        assert_eq!(reply(0, &[0xa0]), CANCELLED.to_le_bytes());
        assert_eq!(reply(CANCELLED, &[0xa1, 1, 1]), CANCELLED.to_le_bytes());
        assert!(reply(0, &[0xa1, 1, 1]).ends_with(&[0x44, 0, 0xa1, 1, 1]));
    }

    #[test]
    fn reply_accepts_ctap2_ok_prefixed_and_bare_maps_and_rejects_nonzero_ctap_errors() {
        let bare = [0xa1, 1, 1];
        let prefixed = [0x00, 0xa1, 1, 1];
        let bare_reply = reply(0, &bare);
        let prefixed_reply = reply(0, &prefixed);
        assert_eq!(bare_reply, prefixed_reply);
        assert!(prefixed_reply.ends_with(&[0x44, 0, 0xa1, 1, 1]));

        // Non-zero CTAP2 status bytes (with or without a following map), double
        // 0x00 prefix, bare 0x00, and 0x00 + empty map must all fail closed.
        for bad in [
            &[0x27u8, 0xa1, 1, 1][..],
            &[0x2e],
            &[0x01],
            &[0x00],
            &[0x00, 0xa0],
            &[0x00, 0x00, 0xa1, 1, 1],
        ] {
            assert_eq!(reply(0, bad), CANCELLED.to_le_bytes(), "input {bad:x?}");
        }

        // Oversized prefixed response still respects LIMIT.
        let mut oversized = vec![0x00, 0xa1, 1, 0x59, 0xff, 0xc0];
        oversized.resize(0xffc0 + 6, 0x45);
        assert_eq!(reply(0, &oversized), CANCELLED.to_le_bytes());
    }

    #[test]
    fn sanitize_accepts_and_reencodes_transports_in_allow_and_exclude_lists() {
        // GetAssertion with allowList containing optional transports (in non-canonical key order)
        // alongside a descriptor without transports.
        let mut get = assertion();
        get[1] = 0xa3;
        get.extend(
            b"\x03\x82\
              \xa3\x64type\x6apublic-key\x6atransports\x83\x63usb\x63nfc\x6asmart-card\x62id\x42\xaa\xbb\
              \xa2\x64type\x6apublic-key\x62id\x41\xcc",
        );
        let (clean_get, rp) = sanitize(&get).unwrap();
        assert_eq!(rp, "gate0.invalid");
        assert_eq!(sanitize(&clean_get).unwrap().0, clean_get);
        assert!(clean_get.windows(10).any(|w| w == b"smart-card"));

        // MakeCredential with excludeList containing transports.
        let mut make = b"\x01\xa5\x01\x58\x20".to_vec();
        make.extend([3; 32]);
        make.extend(
            b"\x02\xa1\x62id\x6dgate0.invalid\
              \x03\xa1\x62id\x41\x45\
              \x04\x81\xa2\x63alg\x26\x64type\x6apublic-key\
              \x05\x81\xa3\x62id\x42\x01\x02\x64type\x6apublic-key\x6atransports\x82\x66hybrid\x68internal",
        );
        let (clean_make, rp) = sanitize(&make).unwrap();
        assert_eq!(rp, "gate0.invalid");
        assert_eq!(sanitize(&clean_make).unwrap().0, clean_make);
        assert!(clean_make.windows(6).any(|w| w == b"hybrid"));

        // Empty transports array is valid and idempotent.
        let mut empty_t = assertion();
        empty_t[1] = 0xa3;
        empty_t.extend(b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x80");
        let (clean_empty, _) = sanitize(&empty_t).unwrap();
        assert_eq!(sanitize(&clean_empty).unwrap().0, clean_empty);

        // Invalid transports values and extra keys must be rejected.
        for bad_allow in [
            // Unknown 3rd key instead of transports
            &b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x63foo\x63bar"[..],
            // Non-array transports
            b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x63usb",
            // Non-text transport item
            b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x81\x01",
            // Empty transport string
            b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x81\x60",
            // Disallowed control/space character
            b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x81\x64a\x00bc",
            // Transport string > 32 bytes (33 'a's)
            b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x81\x78\x21aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            // Too many transports (17 items)
            b"\x03\x81\xa3\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x91\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a\x61a",
            // 4th extra key alongside transports
            b"\x03\x81\xa4\x62id\x41\x01\x64type\x6apublic-key\x6atransports\x81\x63usb\x61x\x01",
        ] {
            let mut raw = assertion();
            raw[1] = 0xa3;
            raw.extend(bad_allow);
            assert!(sanitize(&raw).is_none(), "expected reject for {bad_allow:x?}");
        }

        // pubKeyCredParams (key 4 in makeCredential) must still reject transports.
        let mut bad_params = b"\x01\xa4\x01\x58\x20".to_vec();
        bad_params.extend([3; 32]);
        bad_params.extend(
            b"\x02\xa1\x62id\x6dgate0.invalid\
              \x03\xa1\x62id\x41\x45\
              \x04\x81\xa3\x63alg\x26\x64type\x6apublic-key\x6atransports\x81\x63usb",
        );
        assert!(sanitize(&bad_params).is_none());
    }
}
