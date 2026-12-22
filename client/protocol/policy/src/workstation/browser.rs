//! Browser access from a paired Work controller. The HTTPS address never carries a code.

use rubylight_native_api::workstation::{Browser, BrowserOperation, BrowserRequest};
use std::net::Ipv6Addr;

/// The invitation and the resulting visit share the host's deadline.
pub const VISIT_SECONDS: u32 = 3600;

/// Work uses the public HTTPS listener, distinct from the console and native Work TLS.
pub fn address(host: &str, http_port: u16) -> Option<String> {
    let port = http_port.checked_add(2).filter(|_| http_port != 0)?;
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare.parse::<Ipv6Addr>() {
        return Some(format!("https://[{ip}]:{port}/work/"));
    }
    if host.len() > 254
        || host
            .strip_suffix('.')
            .unwrap_or(host)
            .split('.')
            .any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
    {
        return None;
    }
    Some(format!("https://{host}:{port}/work/"))
}

/// A grant may be shown only in response to its original issue operation. An idempotent
/// retry of an already-executed issue omits `issued` so the one-time secret is returned
/// once; a revoke response must never replace a secret with an unrelated new invitation.
pub fn matches_request(request: &BrowserRequest, reply: &Browser) -> bool {
    if request.generation != reply.generation || request.request_id != reply.request_id {
        return false;
    }
    match (&request.operation, &reply.issued) {
        (BrowserOperation::Issue { .. }, Some(grant)) => {
            grant.expires_unix_ms != 0
                && !grant.token.is_empty()
                && grant.token.len() <= rubylight_native_api::workstation::MAX_ATTACHMENT_BYTES
                && grant.token.bytes().all(|b| b.is_ascii_graphic())
        }
        (BrowserOperation::Issue { .. } | BrowserOperation::Revoke { .. }, None) => true,
        (BrowserOperation::Revoke { .. }, Some(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_native_api::workstation::BrowserGrant;

    #[test]
    fn public_page_uses_the_current_base_port_and_brackets_ipv6_once() {
        assert_eq!(
            address("pc.example", 47989).as_deref(),
            Some("https://pc.example:47991/work/")
        );
        for name in ["2001:db8::1", "[2001:db8::1]"] {
            assert_eq!(
                address(name, 48523).as_deref(),
                Some("https://[2001:db8::1]:48525/work/")
            );
        }
        for name in [
            "",
            "pc:8443",
            "pc.example/other",
            "pc@other",
            "pc\nname",
            "pc?",
        ] {
            assert!(address(name, 47989).is_none());
        }
        assert!(address("pc", 0).is_none());
        assert!(address("pc", u16::MAX).is_none());
    }

    #[test]
    fn code_must_match_the_visit_and_request_and_be_absent_on_revoke() {
        let mut request = BrowserRequest {
            attachment: "paired".into(),
            generation: 1,
            request_id: 2,
            operation: BrowserOperation::Issue {
                seconds: VISIT_SECONDS,
            },
        };
        assert!(request.validate().is_ok());
        let mut reply = Browser {
            revision: 3,
            generation: 1,
            request_id: 2,
            grants: vec![],
            issued: Some(BrowserGrant {
                token: "opaque".into(),
                expires_unix_ms: 20,
            }),
        };
        assert!(matches_request(&request, &reply));
        reply.request_id = 1;
        assert!(!matches_request(&request, &reply));
        reply.request_id = 2;
        reply.generation = 2;
        assert!(!matches_request(&request, &reply));
        reply.generation = 1;
        reply.issued.as_mut().unwrap().token.push('\n');
        assert!(!matches_request(&request, &reply));
        reply.issued.as_mut().unwrap().token.pop();
        let retry_reply = Browser {
            issued: None,
            ..reply.clone()
        };
        assert!(matches_request(&request, &retry_reply));
        request.operation = BrowserOperation::Revoke {
            token: "opaque".into(),
        };
        assert!(!matches_request(&request, &reply));
        reply.issued = None;
        assert!(matches_request(&request, &reply));
    }
}
