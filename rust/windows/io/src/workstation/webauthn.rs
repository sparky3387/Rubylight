//! Private security-key bridge between one supervised RDP owner and its
//! SYSTEM broker. The owner never opens a local authenticator. Each binding
//! uses a fresh nonce, including after reattaching to a retained desktop.
mod cbor;
mod plugin;
pub use plugin::set_companion;
pub(super) use plugin::{Companion, Staged, attach};

use crate::ipc::WorkstationMedia;
use anyhow::{Result, ensure};
use std::sync::{Arc, Mutex};

type Id = [u8; 16];
const CANCELLED: u32 = 0x8009_0036;
// One atomic message on the existing PID-checked nonblocking pipe.
const MAX_DATA: usize = 65536 - (1 + 16 + 16 + 16 + 4);
const READY: u8 = 1;
const BIND: u8 = 2;
const STOP: u8 = 3;
const REQUEST: u8 = 4;
const CANCEL: u8 = 5;
const COMPLETE: u8 = 6;

fn send(pipe: &WorkstationMedia, parts: &[&[u8]]) -> Result<()> {
    ensure!(
        pipe.try_send(&parts.concat())?,
        "security key pipe unavailable"
    );
    Ok(())
}

pub enum Event {
    Request {
        ceremony: Id,
        cancellation: Id,
        timeout_ms: u32,
        rp_id: String,
        ctap: Vec<u8>,
    },
    Cancel {
        ceremony: Id,
        cancellation: Id,
    },
}

/// Only one member can own this generation's private endpoint at a time.
pub struct Bridge {
    pipe: WorkstationMedia,
    active: Mutex<Option<Id>>,
}
impl Bridge {
    pub(super) fn connected(pipe: WorkstationMedia, pid: u32) -> Result<Arc<Self>> {
        ensure!(pipe.connected(pid)? && pipe.try_receive()?.as_deref() == Some(&[READY][..]));
        Ok(Arc::new(Self {
            pipe,
            active: Mutex::new(None),
        }))
    }
    pub fn bind(self: &Arc<Self>, nonce: Id) -> Result<Binding> {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(nonce != [0; 16] && active.is_none());
        send(&self.pipe, &[&[BIND], &nonce])?;
        *active = Some(nonce);
        Ok(Binding {
            bridge: self.clone(),
            nonce,
        })
    }
    pub(super) fn interrupt(&self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(nonce) = active.take() {
            let _ = send(&self.pipe, &[&[STOP], &nonce]);
        }
    }
}
pub struct Binding {
    bridge: Arc<Bridge>,
    nonce: Id,
}
impl Binding {
    pub fn poll(&self) -> Result<Option<Event>> {
        let active = self.bridge.active.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(*active == Some(self.nonce));
        let Some(bytes) = self.bridge.pipe.try_receive()? else {
            return Ok(None);
        };
        ensure!(bytes.len() >= 49);
        if bytes[1..17] != self.nonce {
            return Ok(None);
        }
        let ceremony = bytes[17..33].try_into()?;
        let cancellation = bytes[33..49].try_into()?;
        ensure!(ceremony != [0; 16] && cancellation != [0; 16]);
        if bytes[0] == CANCEL && bytes.len() == 49 {
            return Ok(Some(Event::Cancel {
                ceremony,
                cancellation,
            }));
        }
        ensure!(bytes[0] == REQUEST && bytes.len() > 53);
        let timeout_ms = u32::from_le_bytes(bytes[49..53].try_into()?);
        let Some((ctap, rp_id)) = cbor::sanitize(&bytes[53..]) else {
            anyhow::bail!("invalid security key request")
        };
        ensure!(ctap == bytes[53..] && (1..=120000).contains(&timeout_ms));
        Ok(Some(Event::Request {
            ceremony,
            cancellation,
            timeout_ms,
            rp_id,
            ctap,
        }))
    }
    pub fn complete(&self, ceremony: Id, status: u32, data: &[u8]) -> Result<()> {
        let active = self.bridge.active.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(*active == Some(self.nonce));
        let reply = cbor::reply(status, data);
        send(
            &self.bridge.pipe,
            &[&[COMPLETE], &self.nonce, &ceremony, &reply],
        )
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        let mut active = self.bridge.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active == Some(self.nonce) {
            *active = None;
            let _ = send(&self.bridge.pipe, &[&[STOP], &self.nonce]);
        }
    }
}
