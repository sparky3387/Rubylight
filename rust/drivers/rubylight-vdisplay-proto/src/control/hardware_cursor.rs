//! Hardware-cursor control IOCTL payloads (`IOCTL_SET_HARDWARE_CURSOR`,
//! `IOCTL_CLEAR_HARDWARE_CURSOR`).
//!
//! Part of Rubylight's virtual display control plane, based on punktfunk's `pf-driver-proto`
//! by Enrico Bühler (unom), MIT OR Apache-2.0 (<https://github.com/unom/punktfunk>).

use super::{Reader, WireError, Writer};
use crate::cursor;

/// [`super::IOCTL_SET_HARDWARE_CURSOR`] input. Every handle is a value in the driver's
/// WUDFHost, already duplicated there by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetHardwareCursorRequest {
    pub session_id: u64,
    /// Non-zero and new for every hardware-cursor attachment on this monitor, so a closing
    /// capture clearing its generation cannot disarm a newer capture's hardware cursor.
    pub generation: u32,
    /// Maximum cursor width requested (`1..=cursor::MAX_DIM`).
    pub max_width: u32,
    /// Maximum cursor height requested (`1..=cursor::MAX_DIM`).
    pub max_height: u32,
    /// Bytes mapped in `section`, at least [`cursor::SECTION_BYTES`].
    pub section_bytes: u32,
    /// Shared section (`CreateFileMapping`), mapped read-write by the driver.
    pub section: u64,
    /// Event signaled by the driver whenever cursor state, position, or shape changes.
    pub event: u64,
}

impl SetHardwareCursorRequest {
    pub const SIZE: usize = 48;

    #[must_use]
    pub fn encode(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .u64(self.session_id)
            .u32(self.generation)
            .u32(self.max_width)
            .u32(self.max_height)
            .u32(self.section_bytes)
            .u64(self.section)
            .u64(self.event)
            .u64(0)
            .finish()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes, Self::SIZE)?;
        let request = Self {
            session_id: r.u64(),
            generation: r.u32(),
            max_width: r.u32(),
            max_height: r.u32(),
            section_bytes: r.u32(),
            section: r.u64(),
            event: r.u64(),
        };
        if r.u64() != 0 {
            return Err(WireError::Invalid("reserved"));
        }
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<(), WireError> {
        if self.session_id == 0 {
            return Err(WireError::Invalid("session id"));
        }
        if self.generation == 0 {
            return Err(WireError::Invalid("generation"));
        }
        if !(1..=cursor::MAX_DIM).contains(&self.max_width)
            || !(1..=cursor::MAX_DIM).contains(&self.max_height)
        {
            return Err(WireError::Invalid("cursor size"));
        }
        if (self.section_bytes as usize) < cursor::SECTION_BYTES {
            return Err(WireError::Invalid("section size"));
        }
        if self.section == 0
            || self.event == 0
            || self.section == u64::MAX
            || self.event == u64::MAX
        {
            return Err(WireError::Invalid("handle"));
        }
        if self.section == self.event {
            return Err(WireError::Invalid("duplicate handles"));
        }
        Ok(())
    }

    /// Every handle value the request carries, for the host to close remotely if the driver
    /// refuses the IOCTL.
    pub fn handles(&self) -> impl Iterator<Item = u64> + '_ {
        [self.section, self.event].into_iter().filter(|&h| h != 0)
    }
}

/// [`super::IOCTL_CLEAR_HARDWARE_CURSOR`] input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearHardwareCursorRequest {
    pub session_id: u64,
    /// When non-zero, clear only while the monitor's active cursor attachment has this
    /// generation. When zero, clear any active attachment on the monitor.
    pub generation: u32,
}

impl ClearHardwareCursorRequest {
    pub const SIZE: usize = 16;

    #[must_use]
    pub fn encode(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .u64(self.session_id)
            .u32(self.generation)
            .u32(0)
            .finish()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes, Self::SIZE)?;
        let request = Self {
            session_id: r.u64(),
            generation: r.u32(),
        };
        if r.u32() != 0 {
            return Err(WireError::Invalid("reserved"));
        }
        if request.session_id == 0 {
            return Err(WireError::Invalid("session id"));
        }
        Ok(request)
    }
}
