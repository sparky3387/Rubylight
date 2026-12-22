//! Authenticated file cancellation on the current controller connection.
//! The stream id can name an active or paused job. No old keys are retained.

use super::{ClientTransport, Context, Error, Peer, Result, ServerTransport};
use hmac::Mac;
use std::{collections::VecDeque, time::Instant};

const HEADER: usize = 32;
const LENGTH: usize = HEADER + 32;
const DOMAIN: u8 = 6;

fn prefix(peer: Peer) -> [u8; 8] {
    let sender = if peer == Peer::Host { 1 } else { 2 };
    [b'R', b'W', b'F', b'C', 1, sender, 0, 0]
}

fn encode(ctx: &Context, sender: Peer, stream: [u8; 16]) -> Result<[u8; LENGTH]> {
    if stream == [0; 16] || ctx.generation == 0 {
        return Err(Error::Invalid);
    }
    let mut record = [0; LENGTH];
    let (header, tag) = record.split_at_mut(HEADER);
    header[..8].copy_from_slice(&prefix(sender));
    header[8..16].copy_from_slice(&ctx.generation.to_le_bytes());
    header[16..].copy_from_slice(&stream);
    tag.copy_from_slice(&ctx.mac(DOMAIN, header, &[]).finalize().into_bytes());
    Ok(record)
}

fn verify(ctx: &Context, sender: Peer, bytes: &[u8]) -> Result<[u8; 16]> {
    let record: &[u8; LENGTH] = bytes.try_into().map_err(|_| Error::Invalid)?;
    let (header, tag) = record.split_at(HEADER);
    if header[..8] != prefix(sender)
        || header[8..16] != ctx.generation.to_le_bytes()
        || ctx.generation == 0
    {
        return Err(Error::Stale);
    }
    ctx.mac(DOMAIN, header, &[])
        .verify_slice(tag)
        .map_err(|_| Error::Denied)?;
    let id = header[16..].try_into().expect("fixed file stream id");
    if id == [0; 16] {
        return Err(Error::Invalid);
    }
    Ok(id)
}

/// Only records already sent by the host can precede its acknowledgement.
/// Keep the same bounded deadline even when video or other records arrive.
#[derive(Default)]
pub(super) struct Pending(VecDeque<([u8; 16], Instant)>);

impl Pending {
    pub(super) fn into_streams(self) -> Vec<[u8; 16]> {
        self.0.into_iter().map(|(stream, _)| stream).collect()
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.0.front().map(|(_, deadline)| *deadline)
    }

    pub(super) fn discard(&self, frame: &[u8]) -> bool {
        self.0.iter().any(|(id, _)| frame.get(16..32) == Some(id))
    }

    pub(super) fn acknowledge(&mut self, ctx: &Context, record: &[u8]) -> Result<()> {
        let id = verify(ctx, Peer::Host, record)?;
        let Some((expected, until)) = self.0.front() else {
            return Err(Error::Stale);
        };
        if *expected != id {
            return Err(Error::Stale);
        }
        if Instant::now() >= *until {
            return Err(Error::Unavailable);
        }
        self.0.pop_front();
        Ok(())
    }
}

impl ClientTransport {
    /// End this connection and return only ids without an authenticated
    /// receipt. Retries must be re-signed on the same verified controller's
    /// replacement connection. Duplicate commands are idempotent on the host.
    pub fn into_unconfirmed_file_cancels(mut self) -> Vec<[u8; 16]> {
        self.close();
        self.unconfirmed
    }

    /// The caller checks local ownership before asking to discard this exact
    /// stream. Repeated local callbacks while the receipt is pending are inert.
    pub fn cancel_file(&mut self, stream: [u8; 16]) -> Result<()> {
        self.check_deadline()?;
        self.run(|live| {
            let records = &mut live.records;
            if records.cancellations.0.iter().any(|(id, _)| *id == stream) {
                return Ok(());
            }
            if records.cancellations.0.len() >= 64 {
                return Err(Error::Conflict);
            }
            let request = encode(&live.binding.context, Peer::Nightjar, stream)?;
            records
                .cancellations
                .0
                .push_back((stream, Instant::now() + records.timeout));
            records.write(&request)
        })
    }
}

impl ServerTransport {
    /// Acknowledge only after the caller has retired its exact storage pins.
    /// An absent stream is already retired and reveals nothing to the peer.
    pub fn handle_file_cancel(
        &mut self,
        record: &[u8],
        retire: impl FnOnce([u8; 16]) -> Result<()>,
    ) -> Result<()> {
        self.check_deadline()?;
        self.run(|live| {
            let id = verify(&live.binding.0, Peer::Nightjar, record)?;
            retire(id)?;
            live.records
                .write(&encode(&live.binding.0, Peer::Host, id)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroizing;

    fn context(key: u8, generation: u64) -> Context {
        Context {
            token: Zeroizing::new("test".into()),
            generation,
            sequence: 3,
            exporter: Zeroizing::new([key; 32]),
        }
    }

    #[test]
    fn cancellation_binds_peer_generation_stream_and_exporter() {
        let ctx = context(5, 6);
        let stream = [7; 16];
        let wire = encode(&ctx, Peer::Nightjar, stream).unwrap();
        assert_eq!(verify(&ctx, Peer::Nightjar, &wire), Ok(stream));
        assert!(verify(&ctx, Peer::Host, &wire).is_err());
        assert!(verify(&context(5, 7), Peer::Nightjar, &wire).is_err());
        assert!(verify(&context(9, 6), Peer::Nightjar, &wire).is_err());
        assert!(encode(&ctx, Peer::Nightjar, [0; 16]).is_err());
        for i in 0..wire.len() {
            let mut altered = wire;
            altered[i] ^= 1;
            assert!(verify(&ctx, Peer::Nightjar, &altered).is_err());
            assert!(verify(&ctx, Peer::Nightjar, &wire[..i]).is_err());
        }
    }

    #[test]
    fn only_a_matching_ordered_receipt_ends_suppression_and_its_deadline() {
        let ctx = context(5, 6);
        let first = encode(&ctx, Peer::Host, [1; 16]).unwrap();
        let second = encode(&ctx, Peer::Host, [2; 16]).unwrap();
        let mut pending = Pending::default();
        let start = Instant::now() + std::time::Duration::from_secs(5);
        let later = start + std::time::Duration::from_secs(1);
        pending.0.extend([([1; 16], start), ([2; 16], later)]);
        assert!(pending.acknowledge(&ctx, &second).is_err());
        assert!(pending.discard(&first));
        assert!(pending.discard(&second));
        assert!(!pending.discard(&[3; 64]));
        assert_eq!(pending.deadline(), Some(start));
        pending.acknowledge(&ctx, &first).unwrap();
        assert!(!pending.discard(&first));
        assert!(pending.acknowledge(&ctx, &first).is_err());
        assert_eq!(pending.deadline(), Some(later));
        pending.acknowledge(&ctx, &second).unwrap();
        assert!(pending.deadline().is_none());
    }

    #[test]
    fn authenticated_but_late_receipt_cannot_clear_a_pending_cancel() {
        let ctx = context(5, 6);
        let receipt = encode(&ctx, Peer::Host, [1; 16]).unwrap();
        let mut pending = Pending::default();
        pending.0.push_back(([1; 16], Instant::now()));
        assert_eq!(pending.acknowledge(&ctx, &receipt), Err(Error::Unavailable));
        assert!(pending.discard(&receipt));
    }

    #[test]
    fn closing_or_failing_a_connection_preserves_only_unacknowledged_targets() {
        use std::time::Duration;
        for fail in [false, true] {
            let mut test =
                super::super::tests::test_transport(Duration::from_secs(30), Duration::ZERO);
            let result = test.transport.run(|live| {
                let pending = &mut live.records.cancellations;
                let deadline = Instant::now() + Duration::from_secs(5);
                pending.0.extend([([1; 16], deadline), ([2; 16], deadline)]);
                let first = encode(&live.binding, Peer::Host, [1; 16]).unwrap();
                pending.acknowledge(&live.binding, &first)?;
                if fail {
                    Err(Error::Unavailable)
                } else {
                    Ok(())
                }
            });
            assert_eq!(result.is_err(), fail);
            assert_eq!(test.transport.live.is_none(), fail);
            test.transport.close();
            test.transport.close();
            assert_eq!(test.transport.unconfirmed, vec![[2; 16]]);
        }
    }

    #[test]
    fn a_quiet_read_uses_the_cancellation_deadline_before_the_record_timeout() {
        use std::time::Duration;
        let mut test = super::super::tests::test_transport(Duration::from_secs(30), Duration::ZERO);
        let records = &mut test.transport.live.as_mut().unwrap().records;
        let deadline = Instant::now() + Duration::from_secs(5);
        records.cancellations.0.push_back(([1; 16], deadline));
        assert!(records.read(false, None, None).unwrap().is_none());
        assert_eq!(records.stream.socket().until, deadline);
        records.cancellations.0[0].1 = Instant::now();
        assert!(matches!(
            records.read(false, None, None),
            Err(Error::Unavailable)
        ));
    }
}
