//! Host certificate-fingerprint-bound SPAKE2 PIN pairing and exporter key derivation.
//!
//! Adapted from Punktfunk (`crates/core/punktfunk-core/src/quic/pake.rs`,
//! `crates/host/punktfunk-host/src/native/pairing.rs`, and
//! `crates/core/punktfunk-core/src/crypto.rs`, Copyright (c) 2026 unom - Enrico Bühler,
//! MIT License).
//!
//! Wraps [`rubylight_wire::spake2`] with X.509 pairing-certificate verification,
//! SHA-256 certificate fingerprinting, and a single-attempt host ceremony state machine
//! so an active MITM gets at most one online PIN guess and zero offline search.

use crate::crypto::{self, Identity};
use crate::pairing;
use anyhow::{Result, bail};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

pub use rubylight_wire::spake2::{
    AUTH_SIG_CONTEXT, CONFIRM_LEN, ClientPairing, Confirmations, EXPORTER_SECRET_LEN,
    FINGERPRINT_LEN, MEDIA_EXPORTER_LABEL, PAIR_CONFIRM_CLIENT_LABEL, PAIR_CONFIRM_HOST_LABEL,
    PAIR_SESSION_SECRET_LABEL, PairingPake, auth_signed_message, cert_fingerprint_der,
    derive_exporter_subkey, exporter_context, hkdf_expand_sha256, start, start_checked,
    verify_confirmation,
};

const PAIRING_LIFETIME: Duration = Duration::from_secs(300);

/// SHA-256 fingerprint of a PEM-encoded X.509 certificate's DER bytes.
pub fn cert_fingerprint_pem(pem_text: &str) -> Result<[u8; FINGERPRINT_LEN]> {
    let der = crypto::certificate_der(pem_text)?;
    Ok(cert_fingerprint_der(&der))
}

/// SHA-256 fingerprint of a host [`Identity`]'s DER certificate.
pub fn identity_fingerprint(identity: &Identity) -> [u8; FINGERPRINT_LEN] {
    cert_fingerprint_der(&identity.der)
}

/// Verifies a Moonlight/Nightjar self-signed RSA pairing certificate PEM and returns its
/// SHA-256 DER fingerprint.
pub fn verify_and_fingerprint_client_cert(pem_text: &str) -> Result<[u8; FINGERPRINT_LEN]> {
    crypto::verify_pairing_certificate(pem_text)?;
    cert_fingerprint_pem(pem_text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    AwaitingChallenge,
    AwaitingProof,
    Complete,
}

/// Single-attempt host SPAKE2 pairing ceremony bound to both client and host SHA-256
/// fingerprints.
pub struct HostSpake2Pairing {
    pub unique_id: String,
    pub name: String,
    pub client_fp: [u8; FINGERPRINT_LEN],
    pub host_fp: [u8; FINGERPRINT_LEN],
    pub created: Instant,
    pub invite: Option<u32>,
    lifetime: Duration,
    phase: Phase,
    pin: String,
    expected_client_confirm: Option<[u8; CONFIRM_LEN]>,
    session_secret: Option<Zeroizing<[u8; 32]>>,
}

impl Drop for HostSpake2Pairing {
    fn drop(&mut self) {
        self.pin.zeroize();
        if let Some(confirm) = &mut self.expected_client_confirm {
            confirm.zeroize();
        }
    }
}

impl HostSpake2Pairing {
    /// Starts a typed 4-digit PIN SPAKE2 pairing session bound to both X.509 certificates.
    pub fn new(
        unique_id: String,
        name: String,
        client_cert_pem: &str,
        host_identity: &Identity,
        pin: &str,
    ) -> Result<Self> {
        if pin.len() != 4 || !pin.bytes().all(|b| b.is_ascii_digit()) {
            bail!("PIN must contain four digits");
        }
        let client_fp = verify_and_fingerprint_client_cert(client_cert_pem)?;
        Self::from_fingerprints(
            unique_id,
            name,
            client_fp,
            identity_fingerprint(host_identity),
            pin,
            None,
        )
    }

    /// Starts an invite SPAKE2 pairing session with a 32-hex-digit invite secret.
    pub fn for_invite(
        unique_id: String,
        name: String,
        client_cert_pem: &str,
        host_identity: &Identity,
        pin: &str,
        invite: u32,
    ) -> Result<Self> {
        if pin.len() != 32 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("an invite's PIN is 32 hex digits");
        }
        let client_fp = verify_and_fingerprint_client_cert(client_cert_pem)?;
        Self::from_fingerprints(
            unique_id,
            name,
            client_fp,
            identity_fingerprint(host_identity),
            pin,
            Some(invite),
        )
    }

    /// Starts a SPAKE2 pairing session using raw SHA-256 fingerprints (e.g. SPKI DER device key).
    pub fn from_fingerprints(
        unique_id: String,
        name: String,
        client_fp: [u8; FINGERPRINT_LEN],
        host_fp: [u8; FINGERPRINT_LEN],
        pin: &str,
        invite: Option<u32>,
    ) -> Result<Self> {
        pairing::validate_device_name(&name)?;
        if unique_id.is_empty()
            || unique_id.len() > 256
            || !unique_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            bail!("invalid client identity");
        }
        if pin.is_empty() {
            bail!("SPAKE2 PIN must not be empty");
        }
        Ok(Self {
            unique_id,
            name,
            client_fp,
            host_fp,
            created: Instant::now(),
            invite,
            lifetime: PAIRING_LIFETIME,
            phase: Phase::AwaitingChallenge,
            pin: pin.to_owned(),
            expected_client_confirm: None,
            session_secret: None,
        })
    }

    fn require(&mut self, expected: Phase) -> Result<()> {
        if self.phase != expected || self.created.elapsed() > self.lifetime {
            self.phase = Phase::Complete;
            bail!("SPAKE2 pairing request is expired or out of order");
        }
        Ok(())
    }

    /// Processes the client's `spake_a` message, burning the single online guess before returning
    /// `(spake_b, host_confirm)`.
    pub fn start_challenge(
        &mut self,
        client_spake_a: &[u8],
    ) -> Result<(Vec<u8>, [u8; CONFIRM_LEN])> {
        self.require(Phase::AwaitingChallenge)?;
        let started = start_checked(false, &self.pin, &self.client_fp, &self.host_fp);
        self.pin.zeroize();
        let Ok((pake, spake_b)) = started else {
            self.phase = Phase::Complete;
            bail!("malformed host SPAKE2 state");
        };
        let res = pake.finish_with_session_secret(client_spake_a);
        let Ok((confirms, secret)) = res else {
            self.phase = Phase::Complete;
            bail!("malformed client SPAKE2 message");
        };
        self.expected_client_confirm = Some(confirms.client);
        self.session_secret = Some(secret);
        self.phase = Phase::AwaitingProof;
        Ok((spake_b, confirms.host))
    }

    /// Verifies the client's confirmation MAC in constant time, permanently completing this session.
    pub fn finish(&mut self, client_confirm: &[u8; CONFIRM_LEN]) -> Result<()> {
        self.finish_with_session_secret(client_confirm).map(|_| ())
    }

    /// Like [`Self::finish`], returning the derived 32-byte pairing session secret on success.
    pub fn finish_with_session_secret(
        &mut self,
        client_confirm: &[u8; CONFIRM_LEN],
    ) -> Result<Zeroizing<[u8; 32]>> {
        self.require(Phase::AwaitingProof)?;
        self.phase = Phase::Complete;
        let expected = Zeroizing::new(
            self.expected_client_confirm
                .take()
                .ok_or_else(|| anyhow::anyhow!("missing expected client confirmation"))?,
        );
        let secret = self.session_secret.take();
        if !verify_confirmation(&expected, client_confirm) {
            bail!("client SPAKE2 confirmation failed");
        }
        secret.ok_or_else(|| anyhow::anyhow!("missing pairing session secret"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn test_host() -> Identity {
        Identity::from_pem(
            include_str!("../testdata/test-host.pem").into(),
            include_str!("../testdata/test-host.key").into(),
        )
        .unwrap()
    }

    fn test_client() -> Identity {
        Identity::from_pem(
            include_str!("../testdata/test-client.pem").into(),
            include_str!("../testdata/test-client.key").into(),
        )
        .unwrap()
    }

    fn test_other() -> Identity {
        Identity::from_pem(
            include_str!("../testdata/test-other.pem").into(),
            include_str!("../testdata/test-other.key").into(),
        )
        .unwrap()
    }

    #[test]
    fn real_rsa_certificates_pair_via_spake2_and_reject_wrong_pin_or_mitm() {
        let host = test_host();
        let client = test_client();
        let mitm = test_other();
        let cfp = identity_fingerprint(&client);
        let hfp = identity_fingerprint(&host);
        let mitm_fp = identity_fingerprint(&mitm);

        // Matching PIN and matching certificates succeed and derive identical session secrets.
        let mut server_pairing = HostSpake2Pairing::new(
            "client-1".into(),
            "Nightjar".into(),
            &client.certificate,
            &host,
            "4321",
        )
        .unwrap();
        let (client_pairing, ma) = ClientPairing::begin("4321", &cfp, &hfp).unwrap();
        let (mb, host_confirm) = server_pairing.start_challenge(&ma).unwrap();
        let (client_confirm, client_secret) = client_pairing
            .finish_with_session_secret(&mb, &host_confirm)
            .unwrap();
        let host_secret = server_pairing
            .finish_with_session_secret(&client_confirm)
            .unwrap();
        assert_eq!(*client_secret, *host_secret);
        // Second call is rejected (single-use ceremony).
        assert!(server_pairing.finish(&client_confirm).is_err());

        // Active MITM substituting host cert fails on client before client emits proof.
        let mut server_pairing = HostSpake2Pairing::new(
            "client-2".into(),
            "Nightjar".into(),
            &client.certificate,
            &host,
            "4321",
        )
        .unwrap();
        let (client_mitm, ma) = ClientPairing::begin("4321", &cfp, &mitm_fp).unwrap();
        let (mb, host_confirm) = server_pairing.start_challenge(&ma).unwrap();
        assert!(client_mitm.finish(&mb, &host_confirm).is_err());
        // Host also cannot accept a second challenge on the burned session.
        assert!(server_pairing.start_challenge(&ma).is_err());

        // Wrong PIN fails and consumes the single guess.
        let mut server_pairing = HostSpake2Pairing::new(
            "client-3".into(),
            "Nightjar".into(),
            &client.certificate,
            &host,
            "4321",
        )
        .unwrap();
        let (client_bad, ma) = ClientPairing::begin("9999", &cfp, &hfp).unwrap();
        let (mb, host_confirm) = server_pairing.start_challenge(&ma).unwrap();
        assert!(client_bad.finish(&mb, &host_confirm).is_err());
        // Even guessing the real confirmation tag fails with random/zero bytes, and finishes session.
        assert!(server_pairing.finish(&[0u8; 32]).is_err());
        assert!(server_pairing.finish(&[0u8; 32]).is_err());
    }

    #[test]
    fn host_invite_pin_and_exporter_context_cross_check_with_wire() {
        let host = test_host();
        let client = test_client();
        let pin = "0123456789abcdef0123456789ABCDEF";
        let mut sp = HostSpake2Pairing::for_invite(
            "guest-1".into(),
            "Friend".into(),
            &client.certificate,
            &host,
            pin,
            9,
        )
        .unwrap();
        let (cp, ma) = ClientPairing::begin(
            pin,
            &identity_fingerprint(&client),
            &identity_fingerprint(&host),
        )
        .unwrap();
        let (mb, hconfirm) = sp.start_challenge(&ma).unwrap();
        let cconfirm = cp.finish(&mb, &hconfirm).unwrap();
        sp.finish(&cconfirm).unwrap();

        let ctx = exporter_context(
            b"sess-01",
            &identity_fingerprint(&client),
            &identity_fingerprint(&host),
        );
        let mut host_sub = [0u8; 32];
        let mut wire_sub = [0u8; 32];
        derive_exporter_subkey(&[0x42; 32], MEDIA_EXPORTER_LABEL, &ctx, &mut host_sub);
        rubylight_wire::spake2::derive_exporter_subkey(
            &[0x42; 32],
            rubylight_wire::spake2::MEDIA_EXPORTER_LABEL,
            &ctx,
            &mut wire_sub,
        );
        assert_eq!(host_sub, wire_sub);
    }

    #[test]
    fn expired_spake2_session_is_rejected() {
        let mut sp = HostSpake2Pairing::from_fingerprints(
            "client-exp".into(),
            "Phone".into(),
            [1; 32],
            [2; 32],
            "1234",
            None,
        )
        .unwrap();
        sp.lifetime = Duration::ZERO;
        std::thread::sleep(Duration::from_millis(2));
        let (_, ma) = ClientPairing::begin("1234", &[1; 32], &[2; 32]).unwrap();
        assert!(sp.start_challenge(&ma).is_err());
    }

    proptest! {
        #[test]
        fn host_and_wire_spake2_confirmations_match_for_arbitrary_pins_and_fps(
            pin in "[0-9a-f]{4,16}",
            cfp in any::<[u8; 32]>(),
            hfp in any::<[u8; 32]>(),
        ) {
            let mut host = HostSpake2Pairing::from_fingerprints(
                "prop-1".into(),
                "PropDevice".into(),
                cfp,
                hfp,
                &pin,
                None,
            ).unwrap();
            let (client, ma) = rubylight_wire::spake2::ClientPairing::begin(&pin, &cfp, &hfp).unwrap();
            let (mb, hconfirm) = host.start_challenge(&ma).unwrap();
            let (cconfirm, csec) = client.finish_with_session_secret(&mb, &hconfirm).unwrap();
            let hsec = host.finish_with_session_secret(&cconfirm).unwrap();
            prop_assert_eq!(*csec, *hsec);
        }
    }
}
