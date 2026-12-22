//! The optional host APIs (hardware metrics, network path, Sleep PC) and the remote access check
//! against a mock HTTPS host: the pinned certificate, the paths, the content type checked before
//! the body is read, the size limits, and the host identity. Parsing and feature gating are
//! covered in `http/hardware_metrics.rs`, `http/network_path.rs`, `http/power.rs` and
//! `http/remote_check.rs`.

use super::{
    MockHost, Reply, ServerOptions, host_identity, other_host_identity, paired_client, serve_tls,
};
use nightjar_core::http::{
    ClientIdentity, Error, HostApiError, MAX_HARDWARE_METRICS_BYTES, MAX_NETWORK_PATH_BYTES,
    NetworkPath, PowerError, Refusal, RemoteOutcome, ServerInfo,
};

const HOST_ID: &str = "0123-ABCD";
const METRICS: &str = r#"{"version":1,"sampled_at_unix_ms":1791712800000,"interval_ms":1000,"cpu":{"cpu_usage_percent":12.5},"gpus":[]}"#;

/// A paired Rubylight serverinfo that offers both APIs.
fn server_info_xml(unique_id: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><root status_code=\"200\">\
         <hostname>Gaming PC</hostname><uniqueid>{unique_id}</uniqueid><HttpsPort>47984</HttpsPort>\
         <PairStatus>1</PairStatus><currentgame>0</currentgame><state>SUNSHINE_SERVER_FREE</state>\
         <RustHostVersion>3.0.0</RustHostVersion><HardwareMetricsVersion>1</HardwareMetricsVersion>\
         <NetworkPathVersion>1</NetworkPathVersion></root>"
    )
}

fn capabilities() -> nightjar_core::http::HostCapabilities {
    ServerInfo::parse(&server_info_xml(HOST_ID), 47989)
        .unwrap()
        .capabilities
}

fn reply(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status,
        content_type,
        cache_control: None,
        body: body.into(),
    }
}

/// Serves `handler(path)` over TLS with the certificate of `identity`, asking for a client
/// certificate. Write errors are ignored: the client may hang up after the headers.
fn serve_as(
    identity: &ClientIdentity,
    handler: impl Fn(&str) -> Reply + Send + 'static,
) -> MockHost {
    serve_tls(
        identity,
        ServerOptions {
            mandatory_client_cert: true,
            read_body: false,
            ignore_write_errors: true,
        },
        move |_method, path, _body| handler(path),
    )
}

fn serve(handler: impl Fn(&str) -> Reply + Send + 'static) -> MockHost {
    serve_as(host_identity(), handler)
}

fn seen_paths_and_certs(host: &MockHost) -> Vec<(String, bool)> {
    host.seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| (s.path.clone(), s.client_certificate.is_some()))
        .collect()
}

fn malformed(result: Result<impl std::fmt::Debug, HostApiError>, needle: &str) -> bool {
    matches!(&result, Err(HostApiError::Host(Error::Malformed(m))) if m.contains(needle))
}

#[test]
fn hardware_metrics_are_read_over_pinned_https() {
    let host = serve(|_| reply(200, "application/json; charset=utf-8", METRICS));
    let sample = paired_client(&host)
        .hardware_metrics(&capabilities())
        .unwrap();
    assert_eq!(sample.cpu.get("cpu_usage_percent"), Some(12.5));
    assert_eq!(
        seen_paths_and_certs(&host),
        [("/api/hardware-metrics".to_owned(), true)]
    );
}

#[test]
fn another_content_type_is_refused_before_the_body_is_read() {
    // The body is far over the limit: only a check before reading it says "not JSON".
    let body = vec![b'x'; 4 * MAX_HARDWARE_METRICS_BYTES];
    let host = serve(move |_| reply(200, "text/html", body.clone()));
    let client = paired_client(&host);
    assert!(malformed(
        client.hardware_metrics(&capabilities()),
        "is not JSON"
    ));
    assert!(malformed(
        client.network_path(&capabilities()),
        "is not JSON"
    ));
}

#[test]
fn oversized_bodies_are_refused() {
    let host = serve(|path| {
        let limit = if path == "/api/network-path" {
            MAX_NETWORK_PATH_BYTES
        } else {
            MAX_HARDWARE_METRICS_BYTES
        };
        reply(200, "application/json", vec![b' '; limit + 1])
    });
    let client = paired_client(&host);
    assert!(malformed(
        client.hardware_metrics(&capabilities()),
        "exceeds"
    ));
    assert!(malformed(client.network_path(&capabilities()), "exceeds"));
}

#[test]
fn the_network_path_is_read_over_pinned_https() {
    let host = serve(|_| reply(200, "application/json", r#"{"version":1,"kind":"relay"}"#));
    assert_eq!(
        paired_client(&host).network_path(&capabilities()).unwrap(),
        NetworkPath::Relay
    );
    assert_eq!(
        seen_paths_and_certs(&host),
        [("/api/network-path".to_owned(), true)]
    );
}

fn remote_host(identity: &ClientIdentity, unique_id: &'static str) -> MockHost {
    serve_as(identity, move |path| match path {
        "/serverinfo" => reply(200, "application/xml", server_info_xml(unique_id)),
        "/api/network-path" => reply(200, "application/json", r#"{"version":1,"kind":"direct"}"#),
        _ => reply(404, "text/plain", "not found"),
    })
}

#[test]
fn the_remote_check_verifies_the_paired_host_and_reads_the_path() {
    let host = remote_host(host_identity(), HOST_ID);
    let check = paired_client(&host).remote_check(HOST_ID).unwrap();
    assert!(
        matches!(
            &check.outcome,
            RemoteOutcome::Verified { server_info, path: Ok(NetworkPath::Direct) }
                if server_info.unique_id == HOST_ID
        ),
        "{:?}",
        check.outcome
    );
    assert_eq!(check.stats.loss_percent(), Some(0.0));
    assert!(check.stats.latency_ms().is_some() && check.stats.jitter_ms().is_some());
    let seen = seen_paths_and_certs(&host);
    assert_eq!(seen.len(), 6);
    assert!(
        seen[..5]
            .iter()
            .all(|(path, cert)| path == "/serverinfo" && *cert)
    );
}

#[test]
fn another_pc_at_the_address_is_the_wrong_host() {
    let host = remote_host(host_identity(), "other-pc");
    let check = paired_client(&host).remote_check(HOST_ID).unwrap();
    assert!(
        matches!(check.outcome, RemoteOutcome::WrongHost),
        "{:?}",
        check.outcome
    );
    // The first answer ends the check, and the path is never asked.
    assert_eq!(host.seen.lock().unwrap().len(), 1);
}

#[test]
fn another_certificate_is_unreachable_not_verified() {
    let other = other_host_identity();
    let host = remote_host(other, HOST_ID);
    let check = paired_client(&host).remote_check(HOST_ID).unwrap();
    assert!(
        matches!(
            check.outcome,
            RemoteOutcome::Unreachable(Error::CertificateMismatch)
        ),
        "{:?}",
        check.outcome
    );
    assert_eq!(check.stats.loss_percent(), Some(100.0));
    assert!(host.seen.lock().unwrap().is_empty());
}

const SLEEP_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

/// A power reply as Vibepollo and Rubylight write it.
fn power_document(status: u16, message: &str, token: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root status_code=\"{status}\" status_message=\"{message}\">\
         <PowerActionVersion>1</PowerActionVersion><SleepSupported>1</SleepSupported>\
         <SleepAllowed>1</SleepAllowed><SleepAvailable>{}</SleepAvailable>\
         <SleepActiveSessionPolicy>idle-only</SleepActiveSessionPolicy><SleepToken>{token}</SleepToken>\
         <SleepTokenLifetimeSeconds>30</SleepTokenLifetimeSeconds>\
         <SleepAccepted>{}</SleepAccepted></root>",
        u8::from(!token.is_empty()),
        u8::from(status == 202)
    )
}

#[test]
fn sleep_spends_the_offered_token_in_an_empty_post() {
    let host = serve(|path| match path {
        "/power-actions/v1" => reply(200, "application/xml", power_document(200, "", SLEEP_TOKEN)),
        "/power-actions/v1/sleep" => reply(
            202,
            "application/xml",
            power_document(
                202,
                "Sleep request accepted; native completion is not confirmed",
                "",
            ),
        ),
        _ => reply(404, "text/plain", "not found"),
    });
    let client = paired_client(&host);
    let offer = client.power_capabilities().unwrap();
    let token = offer.token.unwrap();
    let accepted = client.sleep(&token).unwrap();
    assert!(accepted.accepted && accepted.token.is_none());
    let seen = host.seen.lock().unwrap();
    let lines: Vec<&str> = seen
        .iter()
        .map(|s| s.head.lines().next().unwrap())
        .collect();
    // Only the token: Vibepollo answers 400 to any other query argument.
    assert_eq!(
        lines,
        [
            "GET /power-actions/v1 HTTP/1.1".to_owned(),
            format!("POST /power-actions/v1/sleep?token={SLEEP_TOKEN} HTTP/1.1"),
        ]
    );
    assert!(
        seen[1].head.contains("\r\nContent-Length: 0\r\n"),
        "{}",
        seen[1].head
    );
    assert!(
        !seen[1].head.to_ascii_lowercase().contains("content-type"),
        "{}",
        seen[1].head
    );
    assert!(
        !seen[1].head.to_ascii_lowercase().contains("origin"),
        "{}",
        seen[1].head
    );
    assert!(seen.iter().all(|s| s.client_certificate.is_some()));
}

#[test]
fn a_refused_sleep_keeps_the_hosts_reason() {
    let message = "End all applications and sessions before requesting sleep";
    let host = serve(move |_| reply(409, "application/xml", power_document(409, message, "")));
    match paired_client(&host).sleep(SLEEP_TOKEN) {
        Err(PowerError::Refused {
            refusal: Refusal::Conflict,
            reply,
        }) => {
            assert_eq!(
                (reply.status, reply.message.as_str(), reply.accepted),
                (409, message, false)
            );
        }
        other => panic!("{other:?}"),
    }
    // A host without the API is not a refusal, and never a success.
    let host = serve(|_| reply(404, "text/html", "<html>no</html>"));
    assert!(matches!(
        paired_client(&host).power_capabilities(),
        Err(PowerError::Host(Error::NotFound(_)))
    ));
}

#[test]
fn a_failed_certificate_check_under_http_200_is_the_hosts_401() {
    // Vibepollo's on_verify_failed: HTTP 200, a bare root, no power fields.
    const BODY: &str = "<root status_code=\"401\" status_message=\"The client is not authorized. \
                        Certificate verification failed.\"/>";
    let host = serve(|_| reply(200, "application/xml", BODY));
    let client = paired_client(&host);
    for result in [client.power_capabilities(), client.sleep(SLEEP_TOKEN)] {
        match result {
            Err(PowerError::Host(Error::Status { code: 401, message })) => {
                assert_eq!(
                    message,
                    "The client is not authorized. Certificate verification failed."
                );
            }
            other => panic!("{other:?}"),
        }
    }
}
