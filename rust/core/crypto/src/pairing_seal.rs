//! Ephemeral P-256 ECDH sealing of WebRTC pairing credentials: the host seals
//! a new device's `{clientId, clientSecret}` to the ephemeral public key the
//! client sent with `request-pairing`, so the long-term secret never crosses a
//! plain `ws://` connection in the clear.
//!
//! The client generates one ephemeral keypair per pairing attempt and sends
//! the public key (65-byte uncompressed point, hex). The host generates its
//! own ephemeral keypair for the reply, derives the ECDH shared secret, runs
//! HKDF-SHA256 (the in-tree `rubylight-wire` helpers) and seals with
//! AES-256-GCM (`ring`). The sealed blob is
//! `host_public_key (65) || nonce (12) || ciphertext+tag`, hex-encoded. The
//! AAD binds the blob to this protocol, the issued `clientId` and the
//! connection's single-use auth nonce; both ephemeral keys are discarded
//! after the one reply, so a blob cannot be replayed on another connection.
//!
//! Browsers match this with WebCrypto: ECDH P-256 `deriveBits(256)` yields
//! the same 32-byte X coordinate `ring` hands to HKDF, and the raw exported
//! public key is the same 65-byte uncompressed point. The parameter strings
//! below are mirrored in `butterpollo-session`'s WebRTC protocol module and
//! in the TypeScript clients; keep all three in step.
use ring::{
    agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral},
    rand::{SecureRandom, SystemRandom},
};
use rubylight_wire::spake2::{hkdf_expand_sha256, hkdf_extract_sha256};
use zeroize::{Zeroize, Zeroizing};

/// Bytes of an uncompressed P-256 public key (`0x04 || X || Y`).
pub const PAIRING_PUBLIC_KEY_BYTES: usize = 65;
/// HKDF-SHA256 salt for the sealing key.
pub const PAIRING_SEAL_SALT: &str = "moonlight-webrtc-tv-pairing-seal-salt-v1";
/// HKDF-SHA256 info for the sealing key.
pub const PAIRING_SEAL_INFO: &str = "moonlight-webrtc-tv-pairing-seal-v1";
/// AAD label prefix; AAD is `label:clientId:connectionNonceHex`.
pub const PAIRING_SEAL_AAD_LABEL: &str = "moonlight-webrtc-tv-pairing-sealed-v1";

const SEAL_NONCE_BYTES: usize = 12;
const SEAL_TAG_BYTES: usize = 16;
/// Upper bound on a hex-encoded `pairedSealed` blob (real blobs are ~400 hex chars).
const MAX_SEALED_HEX_LEN: usize = 8192;

/// The credentials inside a sealed pairing reply. Never logged.
pub struct SealedCredentials {
    pub client_id: String,
    pub secret: String,
}

impl Drop for SealedCredentials {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl std::fmt::Debug for SealedCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedCredentials")
            .field("client_id", &self.client_id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// A client's ephemeral pairing keypair, good for the one pairing attempt it
/// was generated for. Unsealing consumes it.
pub struct PairingEphemeralKey {
    private: EphemeralPrivateKey,
}

impl PairingEphemeralKey {
    pub fn generate() -> Option<Self> {
        EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())
            .ok()
            .map(|private| Self { private })
    }

    /// The 65-byte uncompressed public key in lower-case hex, to send as
    /// `pairingPublicKey`.
    pub fn public_key_hex(&self) -> Option<String> {
        let public = self.private.compute_public_key().ok()?;
        Some(hex::encode(public.as_ref()))
    }

    /// Opens a `pairedSealed` blob for `client_id` on the connection whose
    /// single-use auth nonce is `nonce_hex`. `None` on any mismatch — wrong
    /// key, wrong client, wrong connection, or a tampered blob.
    pub fn unseal_paired(
        self,
        client_id: &str,
        nonce_hex: &str,
        sealed_hex: &str,
    ) -> Option<SealedCredentials> {
        if sealed_hex.len() > MAX_SEALED_HEX_LEN {
            return None;
        }
        let blob = hex::decode(sealed_hex).ok()?;
        if blob.len() <= PAIRING_PUBLIC_KEY_BYTES + SEAL_NONCE_BYTES + SEAL_TAG_BYTES {
            return None;
        }
        let host_public = &blob[..PAIRING_PUBLIC_KEY_BYTES];
        let nonce: &[u8; SEAL_NONCE_BYTES] = blob
            [PAIRING_PUBLIC_KEY_BYTES..PAIRING_PUBLIC_KEY_BYTES + SEAL_NONCE_BYTES]
            .try_into()
            .ok()?;
        let ciphertext = &blob[PAIRING_PUBLIC_KEY_BYTES + SEAL_NONCE_BYTES..];
        let peer = UnparsedPublicKey::new(&ECDH_P256, host_public);
        let shared =
            Zeroizing::new(agree_ephemeral(self.private, &peer, |secret| secret.to_vec()).ok()?);
        let key = derive_seal_key(&shared);
        let aead = seal_key(&key)?;
        let mut data = Zeroizing::new(ciphertext.to_vec());
        let aad = seal_aad(client_id, nonce_hex);
        let plaintext = aead
            .open_in_place(
                ring::aead::Nonce::assume_unique_for_key(*nonce),
                ring::aead::Aad::from(&aad),
                &mut data,
            )
            .ok()?;
        let value: serde_json::Value = serde_json::from_slice(plaintext).ok()?;
        let sealed_id = value.get("clientId")?.as_str()?;
        if sealed_id != client_id {
            return None;
        }
        let secret = value.get("clientSecret")?.as_str()?.to_owned();
        Some(SealedCredentials {
            client_id: client_id.to_owned(),
            secret,
        })
    }
}

/// Whether `client_public_key_hex` is a usable P-256 public key: right shape
/// and a point on the curve (a throwaway ECDH agreement decides).
pub fn pairing_public_key_valid(client_public_key_hex: &str) -> bool {
    let Some(bytes) = decode_public_key(client_public_key_hex) else {
        return false;
    };
    let peer = UnparsedPublicKey::new(&ECDH_P256, &bytes);
    let Some(private) = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).ok() else {
        return false;
    };
    agree_ephemeral(private, &peer, |_| ()).is_ok()
}

/// Seals `{"clientId":…,"clientSecret":…}` for the client holding the private
/// half of `client_public_key_hex`, bound to `client_id` and the connection
/// nonce `nonce_hex`. Returns the hex blob, or `None` if the key is unusable.
pub fn seal_paired_credentials(
    client_public_key_hex: &str,
    client_id: &str,
    nonce_hex: &str,
    secret_hex: &str,
) -> Option<String> {
    let client_public = decode_public_key(client_public_key_hex)?;
    let host = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).ok()?;
    let host_public = host.compute_public_key().ok()?.as_ref().to_vec();
    let peer = UnparsedPublicKey::new(&ECDH_P256, &client_public);
    let shared = Zeroizing::new(agree_ephemeral(host, &peer, |secret| secret.to_vec()).ok()?);
    let key = derive_seal_key(&shared);
    let aead = seal_key(&key)?;
    let aad = seal_aad(client_id, nonce_hex);
    let mut plaintext = Zeroizing::new(
        serde_json::json!({
            "clientId": client_id,
            "clientSecret": secret_hex,
        })
        .to_string()
        .into_bytes(),
    );
    let mut nonce = [0u8; SEAL_NONCE_BYTES];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let mut ciphertext = Vec::with_capacity(plaintext.len() + SEAL_TAG_BYTES);
    ciphertext.extend_from_slice(&plaintext);
    plaintext.zeroize();
    let sealed = aead.seal_in_place_append_tag(
        ring::aead::Nonce::assume_unique_for_key(nonce),
        ring::aead::Aad::from(&aad),
        &mut ciphertext,
    );
    if sealed.is_err() {
        ciphertext.zeroize();
        return None;
    }
    let mut blob =
        Vec::with_capacity(PAIRING_PUBLIC_KEY_BYTES + SEAL_NONCE_BYTES + ciphertext.len());
    blob.extend_from_slice(&host_public);
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    Some(hex::encode(blob))
}

fn decode_public_key(hex_text: &str) -> Option<Vec<u8>> {
    if hex_text.len() != PAIRING_PUBLIC_KEY_BYTES * 2 {
        return None;
    }
    hex::decode(hex_text).ok()
}

fn derive_seal_key(shared_secret: &[u8]) -> Zeroizing<[u8; 32]> {
    let prk = Zeroizing::new(hkdf_extract_sha256(
        PAIRING_SEAL_SALT.as_bytes(),
        shared_secret,
    ));
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf_expand_sha256(&prk, &[PAIRING_SEAL_INFO.as_bytes()], &mut *key);
    key
}

fn seal_aad(client_id: &str, nonce_hex: &str) -> Vec<u8> {
    format!("{PAIRING_SEAL_AAD_LABEL}:{client_id}:{nonce_hex}").into_bytes()
}

fn seal_key(key: &[u8; 32]) -> Option<ring::aead::LessSafeKey> {
    Some(ring::aead::LessSafeKey::new(
        ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key).ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT_ID: &str = "00112233445566778899aabbccddeeff";
    const NONCE: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebf";
    const SECRET: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    fn sealed_for(key: &PairingEphemeralKey) -> String {
        seal_paired_credentials(&key.public_key_hex().unwrap(), CLIENT_ID, NONCE, SECRET).unwrap()
    }

    #[test]
    fn a_sealed_reply_opens_for_the_client_that_asked() {
        let client = PairingEphemeralKey::generate().unwrap();
        let public = client.public_key_hex().unwrap();
        assert_eq!(public.len(), PAIRING_PUBLIC_KEY_BYTES * 2);
        assert!(public.starts_with("04"), "{public}");
        assert!(pairing_public_key_valid(&public));
        assert_ne!(
            PairingEphemeralKey::generate()
                .unwrap()
                .public_key_hex()
                .unwrap(),
            public,
            "each attempt gets a fresh key"
        );
        let sealed = sealed_for(&client);
        assert!(!sealed.contains(SECRET));
        let opened = client.unseal_paired(CLIENT_ID, NONCE, &sealed).unwrap();
        assert_eq!(opened.client_id, CLIENT_ID);
        assert_eq!(opened.secret, SECRET);
        assert!(!format!("{opened:?}").contains(SECRET));
    }

    #[test]
    fn a_sealed_reply_opens_for_no_other_key_client_or_connection() {
        // Another ephemeral key (a different pairing attempt, or an attacker).
        let client = PairingEphemeralKey::generate().unwrap();
        let sealed = sealed_for(&client);
        let other = PairingEphemeralKey::generate().unwrap();
        assert!(other.unseal_paired(CLIENT_ID, NONCE, &sealed).is_none());
        // The first client is unused from here on; it has no Drop impl to run early.
        // The same key against a different clientId (the AAD names it).
        let client = PairingEphemeralKey::generate().unwrap();
        let sealed = sealed_for(&client);
        assert!(
            client
                .unseal_paired("ffeeddccbbaa99887766554433221100", NONCE, &sealed)
                .is_none()
        );
        // The same key on a different connection (its nonce differs).
        let client = PairingEphemeralKey::generate().unwrap();
        let sealed = sealed_for(&client);
        assert!(
            client
                .unseal_paired(CLIENT_ID, &"00".repeat(32), &sealed)
                .is_none()
        );
    }

    #[test]
    fn garbage_keys_and_blobs_are_refused() {
        // 0x04 followed by zeroes is well-shaped hex but not a curve point.
        let not_a_point = format!("04{}", "00".repeat(64));
        assert!(!pairing_public_key_valid(&not_a_point));
        assert!(seal_paired_credentials(&not_a_point, CLIENT_ID, NONCE, SECRET).is_none());
        assert!(!pairing_public_key_valid("zz"));
        assert!(!pairing_public_key_valid("04"));
        assert!(!pairing_public_key_valid(""));
        let client = PairingEphemeralKey::generate().unwrap();
        assert!(client.unseal_paired(CLIENT_ID, NONCE, "garbage").is_none());
        let client = PairingEphemeralKey::generate().unwrap();
        let sealed = sealed_for(&client);
        let mut blob = hex::decode(&sealed).unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        assert!(
            client
                .unseal_paired(CLIENT_ID, NONCE, &hex::encode(&blob))
                .is_none(),
            "a tampered tag must not open"
        );
        // Oversized hex inputs are rejected before decoding.
        let huge_hex = "00".repeat(MAX_SEALED_HEX_LEN);
        let client = PairingEphemeralKey::generate().unwrap();
        assert!(client.unseal_paired(CLIENT_ID, NONCE, &huge_hex).is_none());
        assert!(!pairing_public_key_valid(&huge_hex));
    }
}
