//! Pure challenge-response codec for fresh local Windows console confirmation
//! per worker identity check.
//!
//! The dedicated local OS pipe is the authentication and trust boundary. This
//! module does no I/O, networking, logging or scheduling; it binds each fresh
//! challenge and sequence number to a validated, pinned [`Identity`] via a
//! domain-separated SHA-256 digest without placing raw OS IDs on the wire.

use super::{ProviderError, Result, WorkerStamp, require};
use crate::workstation::child::ChildSessions;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const DOMAIN: &[u8] = b"Rubylight.Workstation.Confirmation.v1\0";
const REQUEST_LEN: usize = 24;
const RESPONSE_LEN: usize = 40;

/// Validated, opaque local workstation identity pinned across confirmations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pair: ChildSessions,
    stamp: WorkerStamp,
    parent_logon_time: i64,
    child_logon_time: i64,
}

impl Identity {
    pub fn new(
        pair: ChildSessions,
        stamp: WorkerStamp,
        parent_logon_time: i64,
        child_logon_time: i64,
    ) -> Result<Self> {
        pair.validate().map_err(|_| ProviderError::Unavailable)?;
        require(
            !matches!(stamp.pid, 0 | u32::MAX)
                && stamp.logon != 0
                && parent_logon_time > 0
                && child_logon_time > parent_logon_time
                && u64::try_from(child_logon_time)
                    .is_ok_and(|child_logon| stamp.created >= child_logon),
        )?;
        Ok(Self {
            pair,
            stamp,
            parent_logon_time,
            child_logon_time,
        })
    }
}

/// Client side of one authenticated local confirmation pipe.
#[derive(Default)]
pub struct Client {
    pinned: Option<Identity>,
    sequence: u64,
    poisoned: bool,
}

impl Client {
    pub fn confirm(
        &mut self,
        local: Identity,
        exchange: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    ) -> Result<()> {
        self.confirm_with_nonce(local, Uuid::new_v4().into_bytes(), exchange)
    }

    fn confirm_with_nonce(
        &mut self,
        local: Identity,
        nonce: [u8; 16],
        exchange: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    ) -> Result<()> {
        require(!self.poisoned)?;
        self.poisoned = true;
        require(nonce != [0; 16])?;
        if let Some(pinned) = self.pinned {
            require(pinned == local)?;
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ProviderError::Unavailable)?;
        let request = encode_request(sequence, nonce);
        let reply = exchange(&request)?;
        let reply: [u8; RESPONSE_LEN] = reply.try_into().map_err(|_| ProviderError::Unavailable)?;
        let expected = compute_digest(&request, local);
        require(reply[..8] == request[..8] && bool::from(reply[8..].ct_eq(expected.as_slice())))?;
        self.pinned = Some(local);
        self.sequence = sequence;
        self.poisoned = false;
        Ok(())
    }
}

/// Server side of one authenticated local confirmation pipe.
#[derive(Default)]
pub struct Server {
    pinned: Option<Identity>,
    sequence: u64,
    poisoned: bool,
}

impl Server {
    pub fn answer(
        &mut self,
        bytes: &[u8],
        observe: impl FnOnce() -> Result<Identity>,
    ) -> Result<[u8; 40]> {
        require(!self.poisoned)?;
        self.poisoned = true;
        let request: [u8; REQUEST_LEN] =
            bytes.try_into().map_err(|_| ProviderError::Unavailable)?;
        let [s0, s1, s2, s3, s4, s5, s6, s7, nonce @ ..] = request;
        let sequence = u64::from_le_bytes([s0, s1, s2, s3, s4, s5, s6, s7]);
        require(self.sequence.checked_add(1) == Some(sequence) && nonce != [0; 16])?;
        let observed = observe()?;
        if let Some(pinned) = self.pinned {
            require(pinned == observed)?;
        }
        let digest = compute_digest(&request, observed);
        let mut response = [0u8; RESPONSE_LEN];
        response[..8].copy_from_slice(&request[..8]);
        response[8..].copy_from_slice(&digest);
        self.pinned = Some(observed);
        self.sequence = sequence;
        self.poisoned = false;
        Ok(response)
    }
}

fn encode_request(sequence: u64, nonce: [u8; 16]) -> [u8; REQUEST_LEN] {
    let mut request = [0u8; REQUEST_LEN];
    request[..8].copy_from_slice(&sequence.to_le_bytes());
    request[8..].copy_from_slice(&nonce);
    request
}

fn compute_digest(request: &[u8; REQUEST_LEN], identity: Identity) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    hasher.update(request);
    hasher.update(identity.pair.parent.to_le_bytes());
    hasher.update(identity.pair.child.to_le_bytes());
    hasher.update(identity.stamp.pid.to_le_bytes());
    hasher.update(identity.stamp.created.to_le_bytes());
    hasher.update(identity.stamp.logon.to_le_bytes());
    hasher.update(identity.parent_logon_time.to_le_bytes());
    hasher.update(identity.child_logon_time.to_le_bytes());
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hasher.finalize());
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_identity() -> Identity {
        Identity::new(
            ChildSessions {
                parent: 2,
                child: 5,
            },
            WorkerStamp {
                pid: 4242,
                created: 1_000_250,
                logon: 0x0011_2233_4455_6677,
            },
            1_000_100,
            1_000_200,
        )
        .unwrap()
    }

    fn mutated_identities() -> [Identity; 7] {
        let mut variants = [sample_identity(); 7];
        variants[0].pair.parent += 1;
        variants[1].pair.child += 1;
        variants[2].stamp.pid += 1;
        variants[3].stamp.created += 1;
        variants[4].stamp.logon += 1;
        variants[5].parent_logon_time += 1;
        variants[6].child_logon_time += 1;
        variants
    }

    #[test]
    fn identity_validation_enforces_all_invariants() {
        let base = sample_identity();
        let copy = base;
        assert!(base == copy);

        // created == child_logon_time is allowed.
        let exact_created = Identity::new(
            ChildSessions {
                parent: 1,
                child: 2,
            },
            WorkerStamp {
                pid: 99,
                created: 20,
                logon: 1,
            },
            10,
            20,
        );
        assert!(exact_created.is_ok());

        let invalid_cases = [
            // parent 0 / MAX
            (0, 5, 42, 200, 1, 100, 200),
            (u32::MAX, 5, 42, 200, 1, 100, 200),
            // child 0 / MAX
            (2, 0, 42, 200, 1, 100, 200),
            (2, u32::MAX, 42, 200, 1, 100, 200),
            // indistinct session pair
            (2, 2, 42, 200, 1, 100, 200),
            // pid 0 / MAX
            (2, 5, 0, 200, 1, 100, 200),
            (2, 5, u32::MAX, 200, 1, 100, 200),
            // zero logon LUID
            (2, 5, 42, 200, 0, 100, 200),
            // non-positive logon times
            (2, 5, 42, 200, 1, 0, 200),
            (2, 5, 42, 200, 1, -1, 200),
            (2, 5, 42, 200, 1, i64::MIN, 200),
            (2, 5, 42, 200, 1, -10, -5),
            (2, 5, 42, 200, 1, 100, 0),
            // logon ordering parent < child
            (2, 5, 42, 200, 1, 200, 200),
            (2, 5, 42, 200, 1, 201, 200),
            // created < child_logon_time (and zero)
            (2, 5, 42, 0, 1, 100, 200),
            (2, 5, 42, 199, 1, 100, 200),
        ];
        for (parent, child, pid, created, logon, parent_logon_time, child_logon_time) in
            invalid_cases
        {
            assert!(
                Identity::new(
                    ChildSessions { parent, child },
                    WorkerStamp {
                        pid,
                        created,
                        logon,
                    },
                    parent_logon_time,
                    child_logon_time,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn live_confirmation_repeats_with_fresh_challenges() {
        let id = sample_identity();
        let mut client = Client::default();
        let mut server = Server::default();
        let mut seen_nonces = Vec::new();
        let mut observations = 0usize;

        for expected_seq in 1u64..=3 {
            client
                .confirm(id, |req| {
                    assert_eq!(req.len(), REQUEST_LEN);
                    assert_eq!(&req[..8], &expected_seq.to_le_bytes());
                    let nonce: [u8; 16] = req[8..].try_into().unwrap();
                    assert_ne!(nonce, [0; 16]);
                    assert!(!seen_nonces.contains(&nonce));
                    seen_nonces.push(nonce);

                    let response = server.answer(req, || {
                        observations += 1;
                        Ok(id)
                    })?;
                    assert_eq!(&response[..8], &expected_seq.to_le_bytes());
                    Ok(response.to_vec())
                })
                .unwrap();
            assert_eq!(observations, expected_seq as usize);
        }
    }

    #[test]
    fn golden_vector_matches_exact_request_and_response() {
        let id = Identity::new(
            ChildSessions {
                parent: 0x0102_0304,
                child: 0x0506_0708,
            },
            WorkerStamp {
                pid: 0x090a_0b0c,
                created: 0x0102_0304_0506_0709,
                logon: 0x1112_1314_1516_1718,
            },
            0x0102_0304_0506_0700,
            0x0102_0304_0506_0708,
        )
        .unwrap();
        let nonce = [
            0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
            0x1e, 0x1f,
        ];
        let expected_request: [u8; REQUEST_LEN] = [
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15,
            0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
        ];
        let expected_response: [u8; RESPONSE_LEN] = [
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a, 0xd2, 0xd8, 0xf5, 0x9c, 0xe7,
            0xf9, 0x1c, 0x9a, 0x16, 0x36, 0x57, 0x6e, 0x95, 0xdb, 0xa4, 0x1b, 0x97, 0xb5, 0x34,
            0xa6, 0x83, 0x4b, 0x18, 0xd6, 0x10, 0x08, 0x24, 0x7b, 0x57, 0x38, 0xeb,
        ];

        let mut client = Client::default();
        let mut server = Server::default();
        client
            .confirm_with_nonce(id, nonce, |req| {
                assert_eq!(req, expected_request.as_slice());
                let response = server.answer(req, || Ok(id))?;
                assert_eq!(response, expected_response);
                Ok(response.to_vec())
            })
            .unwrap();
    }

    #[test]
    fn stale_delayed_and_tampered_proofs_fail_and_poison_client() {
        let id = sample_identity();

        // Stale reply from sequence 1 replayed on sequence 2.
        let mut client = Client::default();
        let mut server = Server::default();
        let mut first_reply = Vec::new();
        client
            .confirm(id, |req| {
                let response = server.answer(req, || Ok(id))?.to_vec();
                first_reply = response.clone();
                Ok(response)
            })
            .unwrap();
        assert!(client.confirm(id, |_| Ok(first_reply.clone())).is_err());
        assert!(
            client
                .confirm(id, |_| panic!("poisoned client must not call exchange"))
                .is_err()
        );

        // Delayed digest with sequence header rewritten to match sequence 2.
        let mut client = Client::default();
        let mut server = Server::default();
        let mut delayed = Vec::new();
        client
            .confirm(id, |req| {
                let response = server.answer(req, || Ok(id))?.to_vec();
                delayed = response.clone();
                Ok(response)
            })
            .unwrap();
        delayed[..8].copy_from_slice(&2u64.to_le_bytes());
        assert!(client.confirm(id, |_| Ok(delayed)).is_err());
        assert!(
            client
                .confirm(id, |_| panic!("poisoned client must not call exchange"))
                .is_err()
        );

        // Single-bit tamper in the SHA-256 digest.
        let mut client = Client::default();
        let mut server = Server::default();
        assert!(
            client
                .confirm(id, |req| {
                    let mut response = server.answer(req, || Ok(id))?;
                    response[RESPONSE_LEN - 1] ^= 0x01;
                    Ok(response.to_vec())
                })
                .is_err()
        );
        assert!(
            client
                .confirm(id, |_| panic!("poisoned client must not call exchange"))
                .is_err()
        );

        // Invalid reply lengths (too short and too long).
        for bad_len in [0usize, 8, 24, 39, 41, 64] {
            let mut client = Client::default();
            let mut server = Server::default();
            assert!(
                client
                    .confirm(id, |req| {
                        let response = server.answer(req, || Ok(id))?;
                        let mut bad = vec![0u8; bad_len];
                        let copy_len = bad_len.min(RESPONSE_LEN);
                        bad[..copy_len].copy_from_slice(&response[..copy_len]);
                        Ok(bad)
                    })
                    .is_err()
            );
            assert!(
                client
                    .confirm(id, |_| panic!("poisoned client must not call exchange"))
                    .is_err()
            );
        }
    }

    #[test]
    fn every_identity_field_change_is_rejected_and_poisons_peers() {
        let base = sample_identity();

        for mutated in mutated_identities() {
            assert!(base != mutated);

            // 1. Mismatch on initial confirmation fails client verification and poisons client.
            let mut client = Client::default();
            let mut server = Server::default();
            assert!(
                client
                    .confirm(base, |req| {
                        let response = server.answer(req, || Ok(mutated))?;
                        Ok(response.to_vec())
                    })
                    .is_err()
            );
            assert!(
                client
                    .confirm(base, |_| panic!("poisoned client must not call exchange"))
                    .is_err()
            );

            // 2. Changed server observation on repeat fails and poisons both server and client.
            let mut client = Client::default();
            let mut server = Server::default();
            client
                .confirm(base, |req| Ok(server.answer(req, || Ok(base))?.to_vec()))
                .unwrap();
            assert!(
                client
                    .confirm(base, |req| Ok(server.answer(req, || Ok(mutated))?.to_vec()))
                    .is_err()
            );
            let next_req = encode_request(2, [0x22; 16]);
            assert!(
                server
                    .answer(&next_req, || panic!("poisoned server must not observe"))
                    .is_err()
            );
            assert!(
                client
                    .confirm(base, |_| panic!("poisoned client must not call exchange"))
                    .is_err()
            );

            // 3. Changed local identity on repeat fails client without calling exchange.
            let mut client = Client::default();
            let mut server = Server::default();
            client
                .confirm(base, |req| Ok(server.answer(req, || Ok(base))?.to_vec()))
                .unwrap();
            assert!(
                client
                    .confirm(mutated, |_| {
                        panic!("changed local identity must not call exchange")
                    })
                    .is_err()
            );
            assert!(
                client
                    .confirm(base, |_| panic!("poisoned client must not call exchange"))
                    .is_err()
            );
        }
    }

    #[test]
    fn missing_observer_fails_and_poisons_server() {
        let id = sample_identity();

        // Missing observer on initial request.
        let mut server = Server::default();
        let req1 = encode_request(1, [0x33; 16]);
        let mut calls = 0usize;
        assert!(
            server
                .answer(&req1, || {
                    calls += 1;
                    Err(ProviderError::Unavailable)
                })
                .is_err()
        );
        assert_eq!(calls, 1);
        assert!(
            server
                .answer(&req1, || panic!("poisoned server must not observe"))
                .is_err()
        );
        let req2 = encode_request(2, [0x44; 16]);
        assert!(
            server
                .answer(&req2, || panic!("poisoned server must not observe"))
                .is_err()
        );

        // Missing observer on repeat request.
        let mut server = Server::default();
        server.answer(&req1, || Ok(id)).unwrap();
        assert!(
            server
                .answer(&req2, || Err(ProviderError::Unavailable))
                .is_err()
        );
        let req3 = encode_request(3, [0x55; 16]);
        assert!(
            server
                .answer(&req2, || panic!("poisoned server must not observe"))
                .is_err()
        );
        assert!(
            server
                .answer(&req3, || panic!("poisoned server must not observe"))
                .is_err()
        );
    }

    #[test]
    fn transport_failure_poisons_client_without_poisoning_untouched_server() {
        let id = sample_identity();

        // Initial transport error poisons client.
        let mut client = Client::default();
        assert!(
            client
                .confirm(id, |_| Err(ProviderError::Unavailable))
                .is_err()
        );
        assert!(
            client
                .confirm(id, |_| panic!("poisoned client must not call exchange"))
                .is_err()
        );

        // Transport error after a good exchange poisons client individually.
        let mut client = Client::default();
        let mut server = Server::default();
        client
            .confirm(id, |req| Ok(server.answer(req, || Ok(id))?.to_vec()))
            .unwrap();
        assert!(
            client
                .confirm(id, |_| Err(ProviderError::failed("pipe closed")))
                .is_err()
        );
        assert!(
            client
                .confirm(id, |_| panic!("poisoned client must not call exchange"))
                .is_err()
        );
        // Untouched server still accepts the next valid sequence until it fails.
        let req2 = encode_request(2, [0x66; 16]);
        assert!(server.answer(&req2, || Ok(id)).is_ok());
    }

    #[test]
    fn invalid_request_lengths_nonces_and_order_never_observe_and_poison() {
        let id = sample_identity();
        let valid1 = encode_request(1, [0x77; 16]);

        // Invalid request lengths.
        for bad_req in [vec![], vec![1u8; 23], vec![1u8; 25], vec![1u8; 40]] {
            let mut server = Server::default();
            assert!(
                server
                    .answer(&bad_req, || panic!("invalid length must not observe"))
                    .is_err()
            );
            assert!(
                server
                    .answer(&valid1, || panic!("poisoned server must not observe"))
                    .is_err()
            );
        }

        // Zero nonce on initial and repeat requests.
        let zero_nonce_1 = encode_request(1, [0; 16]);
        let mut server = Server::default();
        assert!(
            server
                .answer(&zero_nonce_1, || panic!("zero nonce must not observe"))
                .is_err()
        );
        assert!(
            server
                .answer(&valid1, || panic!("poisoned server must not observe"))
                .is_err()
        );

        let mut server = Server::default();
        server.answer(&valid1, || Ok(id)).unwrap();
        let zero_nonce_2 = encode_request(2, [0; 16]);
        assert!(
            server
                .answer(&zero_nonce_2, || panic!("zero nonce must not observe"))
                .is_err()
        );
        assert!(
            server
                .answer(&encode_request(2, [0x88; 16]), || {
                    panic!("poisoned server must not observe")
                })
                .is_err()
        );

        // Client also refuses a zero nonce without touching transport and poisons itself.
        let mut client = Client::default();
        assert!(
            client
                .confirm_with_nonce(id, [0; 16], |_| {
                    panic!("zero nonce must not call exchange")
                })
                .is_err()
        );
        assert!(
            client
                .confirm(id, |_| panic!("poisoned client must not call exchange"))
                .is_err()
        );

        // Initial wrong sequence numbers (0, 2, u64::MAX).
        for bad_seq in [0u64, 2, u64::MAX] {
            let mut server = Server::default();
            let req = encode_request(bad_seq, [0x99; 16]);
            assert!(
                server
                    .answer(&req, || panic!("out-of-order seq must not observe"))
                    .is_err()
            );
            assert!(
                server
                    .answer(&valid1, || panic!("poisoned server must not observe"))
                    .is_err()
            );
        }

        // After sequence 1: replay (1), wrap/zero (0), and skip (3).
        for bad_seq in [0u64, 1, 3] {
            let mut server = Server::default();
            server.answer(&valid1, || Ok(id)).unwrap();
            let req = encode_request(bad_seq, [0xaa; 16]);
            assert!(
                server
                    .answer(&req, || panic!("out-of-order seq must not observe"))
                    .is_err()
            );
            assert!(
                server
                    .answer(&encode_request(2, [0xab; 16]), || {
                        panic!("poisoned server must not observe")
                    })
                    .is_err()
            );
        }
    }

    #[test]
    fn sequence_exhaustion_fails_without_wrapping_and_poisons_both_peers() {
        let id = sample_identity();
        let mut client = Client {
            pinned: Some(id),
            sequence: u64::MAX - 1,
            poisoned: false,
        };
        let mut server = Server {
            pinned: Some(id),
            sequence: u64::MAX - 1,
            poisoned: false,
        };

        // Sequence u64::MAX is the final valid confirmation.
        client
            .confirm(id, |req| {
                assert_eq!(&req[..8], &u64::MAX.to_le_bytes());
                Ok(server.answer(req, || Ok(id))?.to_vec())
            })
            .unwrap();
        assert_eq!(client.sequence, u64::MAX);
        assert_eq!(server.sequence, u64::MAX);

        // Next client call cannot wrap and poisons client without calling exchange.
        assert!(
            client
                .confirm(id, |_| panic!("exhausted client must not call exchange"))
                .is_err()
        );
        assert!(client.poisoned);

        // Next server call rejects wrap to 0 without observing and poisons server.
        let wrap_req = encode_request(0, [0xbb; 16]);
        assert!(
            server
                .answer(&wrap_req, || panic!("exhausted server must not observe"))
                .is_err()
        );
        assert!(server.poisoned);

        // Replaying u64::MAX on an exhausted server also fails without observing.
        let mut exhausted_server = Server {
            pinned: Some(id),
            sequence: u64::MAX,
            poisoned: false,
        };
        let repeat_max = encode_request(u64::MAX, [0xbc; 16]);
        assert!(
            exhausted_server
                .answer(&repeat_max, || panic!("exhausted server must not observe"))
                .is_err()
        );
        assert!(exhausted_server.poisoned);
    }
}
