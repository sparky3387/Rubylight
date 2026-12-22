//! Owner-helper receive path for authenticated Work microphone blocks.
//! The host checks the live route and age before each request; this bounded
//! binary pipe only transports those exact 5 ms blocks to the local virtual
//! capture endpoint owned by the same limited process as `mstscax`.

use super::service::{media_wire, write_bytes_retry};
use super::{WorkstationMedia, wait_for_pipe};
use anyhow::{Result, ensure};
use butterpollo_media_policy::workstation::playback::BLOCK_EXPIRY;
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

const ACTIVE_POLL: Duration = Duration::from_micros(250);
const IDLE_POLL: Duration = Duration::from_millis(2);
const IDLE_AFTER: Duration = Duration::from_millis(50);
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

/// Serve one owner helper's private microphone pipe for the expected session
/// `generation` until the host removes it or the helper exits. A reply is only
/// an acknowledgement that the block was offered to the local capture queue;
/// the host's pre-send check remains the authority for every block.
pub(super) fn serve_owner(pipe: WorkstationMedia, generation: u64) -> Result<()> {
    ensure!(generation != 0, "invalid microphone generation");
    let mut sequence = 0u64;
    let mut last_message = Instant::now();
    let mut last_poll_delay = Duration::ZERO;
    let mut rx_buf = Zeroizing::new(Vec::with_capacity(
        media_wire::MIC_REQ_HEADER_LEN + media_wire::MIC_SAMPLES * 2,
    ));
    let mut samples = Zeroizing::new([0i16; media_wire::MIC_SAMPLES]);
    loop {
        let ready = match pipe.try_receive_into(&mut rx_buf) {
            Ok(ready) => ready,
            Err(error) => {
                crate::workstation::microphone::clear_pending();
                return Err(error);
            }
        };
        if !ready {
            let delay = if last_message.elapsed() < IDLE_AFTER {
                ACTIVE_POLL
            } else {
                IDLE_POLL
            };
            let wait_started = Instant::now();
            wait_for_pipe(delay);
            last_poll_delay = wait_started.elapsed();
            continue;
        }
        last_message = Instant::now();
        let received = Instant::now();
        let poll_delay = std::mem::take(&mut last_poll_delay);
        let request = match media_wire::decode_mic_request(&rx_buf, &mut samples) {
            Ok(request) => request,
            Err(error) => {
                rx_buf.zeroize();
                samples.zeroize();
                crate::workstation::microphone::clear_pending();
                return Err(error);
            }
        };
        rx_buf.zeroize();
        rx_buf.clear();
        if request.generation != generation || sequence.checked_add(1) != Some(request.sequence) {
            samples.zeroize();
            crate::workstation::microphone::clear_pending();
            anyhow::bail!("workstation microphone sequence changed");
        }
        sequence = request.sequence;
        // Conservatively include the preceding poll wait so waiting for a
        // message never resets the sample expiry budget back to zero.
        let age = Duration::from_micros(u64::from(request.age_us)).saturating_add(poll_delay);
        let remaining = BLOCK_EXPIRY.checked_sub(age);
        let delivered = if request.is_clear {
            crate::workstation::microphone::clear_pending();
            true
        } else {
            remaining.is_some_and(|remaining| {
                crate::workstation::microphone::feed(&samples[..], &|| {
                    received.elapsed() < remaining
                })
                .unwrap_or(false)
            })
        };
        samples.zeroize();
        let reply = media_wire::encode_mic_reply(generation, sequence, delivered)?;
        match write_bytes_retry(&pipe, &reply, Instant::now() + REPLY_TIMEOUT) {
            Ok(true) => {}
            Ok(false) => {
                crate::workstation::microphone::clear_pending();
                anyhow::bail!("workstation microphone reply timed out");
            }
            Err(error) => {
                crate::workstation::microphone::clear_pending();
                return Err(error);
            }
        }
    }
}
