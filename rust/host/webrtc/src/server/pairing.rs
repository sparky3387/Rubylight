//! WebRTC pairing request validation, pending PIN lifecycle and completion.

use super::connection::{Authenticated, Connection, Flow};
use butterpollo_session::webrtc::protocol::{ErrorCode, ServerMessage};
use butterpollo_stream::state::{PinEntry, pairing_notice};
use tokio::sync::oneshot;

pub(super) struct Pairing {
    pub(super) request_id: String,
    /// The client's ephemeral P-256 public key (hex) for this attempt: the
    /// credentials are sealed to it instead of sent in the clear.
    pub(super) sealed_to: Option<String>,
    pub(super) entered: oneshot::Receiver<PinEntry>,
    pub(super) deadline: tokio::time::Instant,
}

/// What came of a pairing request.
pub(super) enum Outcome {
    Entered(Result<PinEntry, oneshot::error::RecvError>),
    Expired,
}

/// Unicode's format characters (Cf, as of Unicode 15.1) and the line and paragraph separators
/// (Zl, Zp): bidi overrides and isolates reorder the text around them, zero-width ones hide
/// in it, and a separator starts a line that can pass for the notice's own. Refusing U+200D
/// also refuses emoji joined with it.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// What is wrong with a pairing device's name, if anything: a format or separator character
/// ([`invisible`]), a digit other than ASCII 0-9
/// (fullwidth, circled, superscript, math bold, Arabic-Indic and the like, which can spell a PIN
/// the ASCII check misses), or ASCII digits that, read in order with anything between them
/// dropped, contain `pin`.
pub(super) fn name_problem(pin: &str, name: &str) -> Option<&'static str> {
    if name.chars().any(invisible) {
        return Some("clientName may not contain format or line separator characters");
    }
    if name.chars().any(|c| c.is_numeric() && !c.is_ascii_digit()) {
        return Some("clientName may use only the digits 0-9");
    }
    let digits: String = name.chars().filter(char::is_ascii_digit).collect();
    (!pin.is_empty() && digits.contains(pin)).then_some("clientName must not contain the PIN")
}

impl Connection {
    pub(super) fn request_pairing(
        &mut self,
        pin: &str,
        name: &str,
        pairing_public_key: Option<&str>,
        out: &mut Vec<ServerMessage>,
    ) {
        if self.client.is_some() {
            out.push(Self::error(
                ErrorCode::AlreadyAuthenticated,
                "request-pairing",
                "This connection is already authenticated",
            ));
            return;
        }
        // The paired secret is a long-term credential and protocol v2 sends it in
        // the `paired` reply. Over plain `ws://` anyone on the path could read
        // that one exchange and sign in as this device from then on, so a pairing
        // that would cross the network in the clear is refused before a PIN is
        // asked for. A client that sends an ephemeral public key gets the reply
        // sealed to it (see `butterpollo_crypto::pairing_seal`), which is safe
        // over plain `ws://`; without one, pairing still works over the HTTPS
        // play/console ports, or from this PC itself over loopback, where the
        // secret never leaves the machine. Anything else fails closed.
        if self.peer.opened.plain() && !self.peer.this_pc && pairing_public_key.is_none() {
            tracing::info!(peer = %self.peer.address, "WebRTC pairing refused: no ephemeral key to seal the device secret for, so it would cross unencrypted ws:// in the clear");
            out.push(Self::error(
                ErrorCode::PairingFailed,
                "request-pairing",
                "Pairing over the unencrypted WebSocket needs a client that encrypts the pairing reply; update the client, or pair over HTTPS instead",
            ));
            return;
        }
        // A key that is not a curve point can never be sealed to: refuse it
        // now, before a PIN is asked for and before the rate limit is spent.
        let sealed_to = match pairing_public_key {
            None => None,
            Some(key) if butterpollo_crypto::pairing_seal::pairing_public_key_valid(key) => {
                Some(key.to_owned())
            }
            Some(_) => {
                tracing::info!(peer = %self.peer.address, "WebRTC pairing refused: pairingPublicKey is not a valid P-256 public key");
                out.push(Self::error(
                    ErrorCode::InvalidMessage,
                    "request-pairing",
                    "pairingPublicKey is not a valid P-256 public key",
                ));
                return;
            }
        };
        // A sealed pairing reply is bound to this connection's challenge nonce.
        // A nonce spent by a failed `authenticate` (right or wrong proof) can
        // never seal one again on this connection, so a keyed request here is
        // refused before any PIN: reconnecting mints a fresh challenge. An
        // unkeyed request seals nothing and is unaffected.
        let pairing_nonce = if sealed_to.is_some() {
            let Some(nonce) = self.challenge.nonce() else {
                tracing::info!(peer = %self.peer.address, "WebRTC pairing refused: this connection's challenge nonce is spent, so a sealed pairing reply cannot be bound to it");
                out.push(Self::error(
                    ErrorCode::PairingFailed,
                    "request-pairing",
                    "Reconnect and pair again: this connection already used its challenge",
                ));
                return;
            };
            Some(nonce.to_owned())
        } else {
            None
        };
        let name = if name.trim().is_empty() {
            "WebRTC client"
        } else {
            name.trim()
        };
        if butterpollo_crypto::pairing::validate_device_name(name).is_err() {
            out.push(Self::error(
                ErrorCode::InvalidMessage,
                "request-pairing",
                "clientName is not a valid device name",
            ));
            return;
        }
        // The console and the tray show the name: a name carrying the PIN would hand the owner
        // the PIN to type for whoever asks. Refused before the rate limit, so a name to fix
        // costs none of the device's requests.
        if let Some(problem) = name_problem(pin, name) {
            tracing::info!(peer = %self.peer.address, problem, "WebRTC pairing refused: the device name");
            out.push(Self::error(
                ErrorCode::InvalidMessage,
                "request-pairing",
                problem,
            ));
            return;
        }
        if !self.clients.may_pair(self.peer.address.ip().to_canonical()) {
            tracing::warn!(peer = %self.peer.address, "WebRTC pairing refused: too many pairing requests from this device in the last minute");
            out.push(Self::error(
                ErrorCode::PairingFailed,
                "request-pairing",
                "Too many pairing requests from this device; wait a minute and try again",
            ));
            return;
        }
        if !self
            .h
            .config
            .read()
            .unwrap()
            .boolean("enable_pairing", true)
        {
            tracing::info!(peer = %self.peer.address, "WebRTC pairing refused: pairing is turned off");
            out.push(Self::error(
                ErrorCode::PairingFailed,
                "request-pairing",
                "Pairing is turned off on this host",
            ));
            return;
        }
        // A new request replaces the connection's old one, and does not
        // raise another notification.
        let again = self.pairing.is_some();
        self.cancel_pairing();
        let address = self.peer.address.ip().to_canonical();
        let (request_id, entered) = self.clients.begin_pairing(&self.h, pin, name, address);
        let deadline = tokio::time::Instant::now() + self.limits.pairing;
        let notice_id = request_id.clone();
        self.pairing_nonce = pairing_nonce;
        self.pairing = Some(Pairing {
            request_id,
            sealed_to,
            entered,
            deadline,
        });
        // The socket may wait for the answer for as long as the request lives.
        self.unauthenticated_until = self.unauthenticated_until.max(deadline);
        tracing::info!(client = name, peer = %self.peer.address, "WebRTC pairing PIN required in the web interface");
        if !again && self.clients.may_notify(address) {
            let (title, text) = pairing_notice(name, address);
            butterpollo_win_io::tray::notify_pairing(&notice_id, &title, &text);
        }
    }

    pub(super) fn cancel_pairing(&mut self) {
        self.pairing_nonce = None;
        if let Some(pairing) = self.pairing.take() {
            self.clients.cancel_pairing(&self.h, &pairing.request_id);
        }
    }

    /// Resolves when the administrator entered the PIN, the request was
    /// withdrawn, or it ran out; never without a request.
    pub(super) async fn pairing_outcome(&mut self) -> Outcome {
        match &mut self.pairing {
            None => std::future::pending().await,
            Some(pairing) => tokio::select! {
                entered = &mut pairing.entered => Outcome::Entered(entered),
                _ = tokio::time::sleep_until(pairing.deadline) => Outcome::Expired,
            },
        }
    }

    pub(super) async fn finish_pairing(
        &mut self,
        outcome: Outcome,
        out: &mut Vec<ServerMessage>,
    ) -> Flow {
        let pairing_nonce = self.pairing_nonce.take();
        let Some(pairing) = self.pairing.take() else {
            return Flow::Continue;
        };
        let failure = |code, text: &str| Self::error(code, "request-pairing", text);
        match outcome {
            Outcome::Expired => {
                self.clients.cancel_pairing(&self.h, &pairing.request_id);
                out.push(failure(
                    ErrorCode::PairingExpired,
                    "The pairing request expired",
                ));
            }
            // The console entry was removed without a PIN.
            Outcome::Entered(Err(_)) => {
                self.clients.cancel_pairing(&self.h, &pairing.request_id);
                out.push(failure(
                    ErrorCode::PairingCancelled,
                    "The pairing request was cancelled",
                ));
            }
            Outcome::Entered(Ok((entered, name, _, approver))) => {
                let seal_nonce = if pairing.sealed_to.is_some() {
                    let Some(nonce) =
                        pairing_nonce.or_else(|| self.challenge.nonce().map(str::to_owned))
                    else {
                        self.clients.cancel_pairing(&self.h, &pairing.request_id);
                        tracing::warn!(peer = %self.peer.address, "WebRTC pairing failed: connection challenge nonce is missing for sealed reply");
                        out.push(failure(
                            ErrorCode::PairingFailed,
                            "Pairing failed: the encrypted pairing reply could not be prepared",
                        ));
                        return Flow::Continue;
                    };
                    Some(nonce)
                } else {
                    None
                };
                let clients = self.clients.clone();
                let h = self.h.clone();
                let request_id = pairing.request_id;
                let entered_name = name.clone();
                let peer_ip = self.peer.address.ip();
                let finished = tokio::task::spawn_blocking(move || {
                    clients.finish_pairing(
                        &h,
                        &request_id,
                        &entered,
                        &entered_name,
                        approver.as_deref(),
                        peer_ip,
                    )
                })
                .await
                .unwrap_or(Err(ErrorCode::InternalError));
                match finished {
                    Err(code) => {
                        let text = match code {
                            ErrorCode::IncorrectPin => "The PIN does not match the one shown",
                            ErrorCode::PairingExpired => "The pairing request expired",
                            _ => "Pairing failed",
                        };
                        if code == ErrorCode::IncorrectPin {
                            tracing::warn!(peer = %self.peer.address, "WebRTC pairing failed: the PIN entered in the console is not the one the device shows");
                        } else {
                            tracing::info!(peer = %self.peer.address, %code, "WebRTC pairing did not complete");
                        }
                        out.push(failure(code, text));
                    }
                    Ok(credentials) => {
                        // The reply is sealed to the client's ephemeral key of
                        // this attempt, bound to this connection's nonce, so
                        // the secret never crosses plain `ws://` in the clear.
                        // The key was validated when the request arrived, so
                        // sealing does not fail in practice; if it ever did,
                        // the pairing fails instead of falling back to plain.
                        let sealed_to = pairing.sealed_to.clone();
                        let sealed = sealed_to.as_deref().zip(seal_nonce.as_deref()).and_then(
                            |(key, nonce)| {
                                butterpollo_crypto::pairing_seal::seal_paired_credentials(
                                    key,
                                    &credentials.client_id,
                                    nonce,
                                    &credentials.secret,
                                )
                            },
                        );
                        if sealed_to.is_some() && sealed.is_none() {
                            tracing::warn!(device = %name, peer = %self.peer.address, "WebRTC pairing failed: the reply could not be sealed to the client's ephemeral key");
                            out.push(failure(
                                ErrorCode::PairingFailed,
                                "Pairing failed: the encrypted pairing reply could not be prepared",
                            ));
                        } else {
                            self.challenge.discard();
                            if self.peer.opened.plain() && !self.peer.this_pc && sealed_to.is_none()
                            {
                                // No ephemeral key: the secret is visible to a
                                // passive observer on the local network during
                                // this one exchange.
                                tracing::warn!(device = %name, peer = %self.peer.address, "WebRTC device paired over plain ws://: its secret crossed the local network unencrypted once. Unpair it on Devices if anyone could watch this network.");
                            }
                            out.push(match sealed {
                                Some(blob) => ServerMessage::paired_sealed(
                                    credentials.client_id.clone(),
                                    blob,
                                ),
                                None => ServerMessage::paired(
                                    credentials.client_id.clone(),
                                    credentials.secret.clone(),
                                ),
                            });
                            if self
                                .clients
                                .authenticate(self.id, &credentials.client_id)
                                .is_ok()
                            {
                                self.client = Some(Authenticated {
                                    client_id: credentials.client_id,
                                    name,
                                });
                                self.startup(out);
                            }
                        }
                    }
                }
            }
        }
        Flow::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Limits, Opened, Peer};
    use super::*;
    use crate::clients::Registered;
    use butterpollo_stream::state::test_support::Fixture;
    use std::time::Duration;

    #[tokio::test]
    async fn failed_authenticate_while_sealed_pairing_is_pending_keeps_nonce_and_seals_reply() {
        let f = Fixture::new();
        let h = f.host.clone();
        let clients = crate::WebRtcRuntime::for_host(&h).clients;
        let client_key = butterpollo_crypto::pairing_seal::PairingEphemeralKey::generate().unwrap();
        let request = format!(
            r#"{{"version":2,"type":"request-pairing","pin":"4321","clientName":"TV","pairingPublicKey":"{}"}}"#,
            client_key.public_key_hex().unwrap()
        );
        let peer = Peer {
            address: ([192, 168, 1, 9], 5000).into(),
            local: ([192, 168, 1, 2], 8000).into(),
            this_pc: false,
            opened: Opened::PlainApp,
        };
        let Registered { id, closed: _ } = clients.open(peer.address.ip()).unwrap();
        let mut state = Connection::new(h.clone(), clients.clone(), Limits::default(), peer, id);
        let nonce = state.challenge.nonce().unwrap().to_owned();
        let mut out = Vec::new();

        let _ = state.handle(&request, &mut out).await;
        assert!(state.pairing.is_some());
        assert_eq!(state.pairing_nonce.as_deref(), Some(nonce.as_str()));

        // Intervening `authenticate` during pending pairing is refused without spending nonce.
        let auth = r#"{"version":2,"type":"authenticate","clientId":"00000000000000000000000000000000","proof":"0000000000000000000000000000000000000000000000000000000000000000"}"#;
        let _ = state.handle(auth, &mut out).await;
        assert!(matches!(
            out.last(),
            Some(ServerMessage::Error {
                request_type,
                code: ErrorCode::AuthenticationFailed,
                ..
            }) if request_type == "authenticate"
        ));
        assert_eq!(state.challenge.nonce(), Some(nonce.as_str()));

        out.clear();
        let outcome = Outcome::Entered(Ok(("4321".into(), "TV".into(), None, None)));
        let _ = state.finish_pairing(outcome, &mut out).await;
        let Some(ServerMessage::Paired {
            client_id,
            client_secret: None,
            paired_sealed: Some(blob),
        }) = out
            .iter()
            .find(|m| matches!(m, ServerMessage::Paired { .. }))
        else {
            panic!("expected sealed paired reply, got {out:?}");
        };
        let opened = client_key
            .unseal_paired(client_id, &nonce, blob)
            .expect("sealed reply must decrypt with original auth-required nonce");
        assert_eq!(opened.client_id, *client_id);
        assert_eq!(opened.secret.len(), 64);
    }

    #[tokio::test]
    async fn sealed_pairing_with_missing_nonce_fails_before_committing_paired_device() {
        let f = Fixture::new();
        let h = f.host.clone();
        let clients = crate::WebRtcRuntime::for_host(&h).clients;
        let client_key = butterpollo_crypto::pairing_seal::PairingEphemeralKey::generate().unwrap();
        let peer = Peer {
            address: ([192, 168, 1, 9], 5000).into(),
            local: ([192, 168, 1, 2], 8000).into(),
            this_pc: false,
            opened: Opened::PlainApp,
        };
        let Registered { id, closed: _ } = clients.open(peer.address.ip()).unwrap();
        let mut state = Connection::new(h.clone(), clients.clone(), Limits::default(), peer, id);
        let (request_id, entered) = clients.begin_pairing(&h, "4321", "TV", peer.address.ip());
        state.challenge.discard();
        state.pairing = Some(Pairing {
            request_id,
            sealed_to: Some(client_key.public_key_hex().unwrap()),
            entered,
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
        });

        let mut out = Vec::new();
        let outcome = Outcome::Entered(Ok(("4321".into(), "TV".into(), None, None)));
        let _ = state.finish_pairing(outcome, &mut out).await;
        assert!(matches!(
            out.as_slice(),
            [ServerMessage::Error {
                request_type,
                code: ErrorCode::PairingFailed,
                ..
            }] if request_type == "request-pairing"
        ));
        assert!(
            h.paired.read().unwrap().clients.is_empty(),
            "must not commit orphaned paired device when nonce is missing"
        );
    }
}
