// Copyright (c) 2026 RamazanKara (https://github.com/RamazanKara/Rubylight)
// SPDX-License-Identifier: MIT

//! Portable `#![no_std]` VHF state machines for Rubylight's first-party virtual
//! keyboard, relative/absolute mouse, and Windows Precision Touchpad endpoints.

use super::{DriverStatus, OwnerToken, SlotState, VhfHandleToken};
use crate::profiles::vhid_input::{
    self, CONSUMER_REPORT_BYTES, CONSUMER_REPORT_ID, KEYBOARD_BITMAP_BYTES, KEYBOARD_CONTAINER_ID,
    KEYBOARD_HARDWARE_IDS_UTF16, KEYBOARD_INSTANCE_ID_UTF16, KEYBOARD_PRODUCT_ID,
    KEYBOARD_REPORT_BYTES, KEYBOARD_REPORT_ID, MOUSE_ABSOLUTE_MAX, MOUSE_ABSOLUTE_REPORT_BYTES,
    MOUSE_ABSOLUTE_REPORT_ID, MOUSE_CONTAINER_ID, MOUSE_HARDWARE_IDS_UTF16,
    MOUSE_INSTANCE_ID_UTF16, MOUSE_MULTIPLIER_FEATURE_ID, MOUSE_NOTCH, MOUSE_PRODUCT_ID,
    MOUSE_RELATIVE_REPORT_BYTES, MOUSE_RELATIVE_REPORT_ID, MOUSE_WHEEL_MULTIPLIER,
    PTP_CAPABILITIES_ID, PTP_CERTIFICATION_BLOB, PTP_CERTIFICATION_ID, PTP_DESCRIPTOR_LEN,
    PTP_FUNCTION_SWITCH_ID, PTP_INPUT_MODE_ID, PTP_INPUT_MODE_TOUCHPAD, PTP_MAX_CONTACTS,
    PTP_TOUCH_ID, PTP_TOUCH_REPORT_BYTES, TOUCHPAD_CONTAINER_ID, TOUCHPAD_HARDWARE_IDS_UTF16,
    TOUCHPAD_INSTANCE_ID_UTF16, TOUCHPAD_PRODUCT_ID, VENDOR_ID, VERSION_NUMBER, consumer_usage_bit,
    ptp_report_descriptor, touchpad_extent,
};
use crate::protocol::{
    RequestHeader, VHID_MAX_TOUCHPAD_CONTACTS, VhidKeyboardSubmitRequest, VhidMouseSubmitRequest,
    VhidOpenTouchpadRequest, VhidTouchpadStatusResponse, VhidTouchpadSubmitRequest, vhid_key_kind,
    vhid_mouse_flags, vhid_touchpad_flags,
};
use crate::report_pump::ReportBuffer;

/// Fixed ring capacity per VHF input endpoint.
pub const VHID_QUEUE_CAPACITY: usize = 64;

/// Which of the three first-party HID input endpoints a VHF child belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VhidKind {
    Keyboard = 0,
    Mouse = 1,
    Touchpad = 2,
}

impl VhidKind {
    pub const ALL: [Self; 3] = [Self::Keyboard, Self::Mouse, Self::Touchpad];

    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Ready-to-submit VHF input report returned under `state_lock`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VhidPendingSubmit {
    pub kind: VhidKind,
    pub vhf: VhfHandleToken,
    pub report_id: u8,
    pub length: u32,
}

/// Plan returned by `begin_open_*` so the driver calls `VhfCreate`/`VhfStart` outside `state_lock`.
#[derive(Clone, Debug)]
pub struct VhidCreatePlan {
    pub kind: VhidKind,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version_number: u16,
    pub container_id: u128,
    pub hardware_ids_utf16: &'static [u16],
    pub instance_id_utf16: &'static [u16],
    pub register_feature_callbacks: bool,
    pub register_write_callback: bool,
}

/// Fixed-capacity FIFO report ring with VHF `ready` credit and an optional `coalescable`
/// tag on each entry (used to keep mouse wake pulses and button edges separate).
#[derive(Clone, Debug)]
pub struct VhidReportQueue {
    ready: bool,
    pub in_flight: ReportBuffer,
    entries: [ReportBuffer; VHID_QUEUE_CAPACITY],
    coalescable: [bool; VHID_QUEUE_CAPACITY],
    head: usize,
    count: usize,
}

impl Default for VhidReportQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl VhidReportQueue {
    pub const fn new() -> Self {
        const EMPTY: ReportBuffer = ReportBuffer {
            data: [0; crate::report_pump::MAX_REPORT_BYTES],
            length: 0,
            report_id: 0,
        };
        Self {
            ready: false,
            in_flight: EMPTY,
            entries: [EMPTY; VHID_QUEUE_CAPACITY],
            coalescable: [false; VHID_QUEUE_CAPACITY],
            head: 0,
            count: 0,
        }
    }

    pub fn reset(&mut self) {
        self.ready = false;
        self.head = 0;
        self.count = 0;
        self.coalescable = [false; VHID_QUEUE_CAPACITY];
    }

    pub fn clear_pending(&mut self) {
        self.head = 0;
        self.count = 0;
        self.coalescable = [false; VHID_QUEUE_CAPACITY];
    }

    pub fn set_ready(&mut self) {
        self.ready = true;
    }

    pub const fn ready(&self) -> bool {
        self.ready
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Pushes a report. If full, evicts the oldest entry so the newest state always wins.
    pub fn push(&mut self, bytes: &[u8], report_id: u8, coalescable: bool) {
        if self.count == VHID_QUEUE_CAPACITY {
            self.head = (self.head + 1) % VHID_QUEUE_CAPACITY;
            self.count -= 1;
        }
        let tail = (self.head + self.count) % VHID_QUEUE_CAPACITY;
        self.entries[tail].store(bytes, report_id);
        self.coalescable[tail] = coalescable;
        self.count += 1;
    }

    /// Mutable access to the tail entry if it matches `report_id` and is coalescable.
    fn tail_coalescable_mut(&mut self, report_id: u8) -> Option<&mut ReportBuffer> {
        if self.count == 0 {
            return None;
        }
        let tail = (self.head + self.count - 1) % VHID_QUEUE_CAPACITY;
        if self.coalescable[tail] && self.entries[tail].report_id == report_id {
            Some(&mut self.entries[tail])
        } else {
            None
        }
    }

    pub fn take(&mut self) -> Option<&ReportBuffer> {
        if !self.ready || self.count == 0 {
            return None;
        }
        self.in_flight = self.entries[self.head];
        self.head = (self.head + 1) % VHID_QUEUE_CAPACITY;
        self.count -= 1;
        self.ready = false;
        Some(&self.in_flight)
    }
}

/// Shared lifecycle metadata for one VHF input child.
#[derive(Clone, Debug)]
pub struct VhidHeader {
    pub state: SlotState,
    pub owner: OwnerToken,
    pub vhf: Option<VhfHandleToken>,
    pub retired_vhf: Option<VhfHandleToken>,
    pub submits_in_flight: u32,
    pub queue: VhidReportQueue,
}

impl Default for VhidHeader {
    fn default() -> Self {
        Self::new()
    }
}

impl VhidHeader {
    pub const fn new() -> Self {
        Self {
            state: SlotState::Empty,
            owner: 0,
            vhf: None,
            retired_vhf: None,
            submits_in_flight: 0,
            queue: VhidReportQueue::new(),
        }
    }

    pub fn reset(&mut self) {
        self.state = SlotState::Empty;
        self.owner = 0;
        self.vhf = None;
        self.retired_vhf = None;
        self.submits_in_flight = 0;
        self.queue.reset();
    }

    pub const fn is_owned_by(&self, owner: OwnerToken) -> bool {
        owner != 0 && self.owner == owner
    }

    pub const fn accepts_vhf_callbacks(&self, stopping: bool, powered: bool) -> bool {
        !stopping
            && powered
            && self.vhf.is_some()
            && matches!(self.state, SlotState::Starting | SlotState::Active)
    }

    pub const fn inactive_status(&self, owner: OwnerToken) -> DriverStatus {
        if self.is_owned_by(owner) && matches!(self.state, SlotState::Lost) {
            DriverStatus::DeviceRemoved
        } else {
            DriverStatus::DeviceNotReady
        }
    }

    fn take_pending(&mut self, kind: VhidKind) -> Option<VhidPendingSubmit> {
        let vhf = self.vhf?;
        let taken = self.queue.take()?;
        self.submits_in_flight += 1;
        Some(VhidPendingSubmit {
            kind,
            vhf,
            report_id: taken.report_id,
            length: taken.length,
        })
    }
}

/// Portable state for the first-party VHF NKRO keyboard + consumer control child.
#[derive(Clone, Debug)]
pub struct VhidKeyboardState {
    pub hdr: VhidHeader,
    pub keys: [u8; KEYBOARD_BITMAP_BYTES],
    pub consumer: u8,
    pub leds: u8,
}

impl Default for VhidKeyboardState {
    fn default() -> Self {
        Self::new()
    }
}

impl VhidKeyboardState {
    pub const fn new() -> Self {
        Self {
            hdr: VhidHeader::new(),
            keys: [0; KEYBOARD_BITMAP_BYTES],
            consumer: 0,
            leds: 0,
        }
    }

    pub fn clear_keys(&mut self) {
        self.keys = [0; KEYBOARD_BITMAP_BYTES];
        self.consumer = 0;
    }

    pub fn reset(&mut self) {
        self.hdr.reset();
        self.clear_keys();
        self.leds = 0;
    }

    pub fn encode_keyboard_report(&self) -> [u8; KEYBOARD_REPORT_BYTES] {
        let mut r = [0u8; KEYBOARD_REPORT_BYTES];
        r[0] = KEYBOARD_REPORT_ID;
        r[1..].copy_from_slice(&self.keys);
        r
    }

    pub fn encode_consumer_report(&self) -> [u8; CONSUMER_REPORT_BYTES] {
        [CONSUMER_REPORT_ID, self.consumer]
    }

    pub fn any_held(&self) -> bool {
        self.consumer != 0 || self.keys.iter().any(|&b| b != 0)
    }

    pub fn apply(&mut self, req: &VhidKeyboardSubmitRequest) -> Result<bool, DriverStatus> {
        if req.reserved != 0 {
            return Err(DriverStatus::InvalidParameter);
        }
        match req.kind {
            vhid_key_kind::KEY => {
                if req.pressed > 1 || req.usage < 0x04 || req.usage > 0xE7 {
                    return Err(DriverStatus::InvalidParameter);
                }
                let idx = usize::from(req.usage) / 8;
                let bit = 1u8 << (req.usage % 8);
                let currently = (self.keys[idx] & bit) != 0;
                let want = req.pressed != 0;
                if currently == want {
                    return Ok(false);
                }
                if want {
                    self.keys[idx] |= bit;
                } else {
                    self.keys[idx] &= !bit;
                }
                let report = self.encode_keyboard_report();
                self.hdr.queue.push(&report, KEYBOARD_REPORT_ID, false);
                Ok(true)
            }
            vhid_key_kind::CONSUMER => {
                if req.pressed > 1 {
                    return Err(DriverStatus::InvalidParameter);
                }
                let Some(bit) = consumer_usage_bit(req.usage) else {
                    return Err(DriverStatus::InvalidParameter);
                };
                let currently = (self.consumer & bit) != 0;
                let want = req.pressed != 0;
                if currently == want {
                    return Ok(false);
                }
                if want {
                    self.consumer |= bit;
                } else {
                    self.consumer &= !bit;
                }
                let report = self.encode_consumer_report();
                self.hdr.queue.push(&report, CONSUMER_REPORT_ID, false);
                Ok(true)
            }
            vhid_key_kind::RELEASE_ALL => {
                let had_keys = self.keys.iter().any(|&b| b != 0);
                let had_consumer = self.consumer != 0;
                self.clear_keys();
                if had_keys {
                    let report = self.encode_keyboard_report();
                    self.hdr.queue.push(&report, KEYBOARD_REPORT_ID, false);
                }
                if had_consumer {
                    let report = self.encode_consumer_report();
                    self.hdr.queue.push(&report, CONSUMER_REPORT_ID, false);
                }
                Ok(had_keys || had_consumer)
            }
            _ => Err(DriverStatus::InvalidParameter),
        }
    }
}

/// Portable state for the first-party VHF relative + absolute mouse child.
#[derive(Clone, Debug)]
pub struct VhidMouseState {
    pub hdr: VhidHeader,
    pub buttons: u8,
    pub scroll: [i32; 2],
    pub multiplier: [i32; 2],
}

impl Default for VhidMouseState {
    fn default() -> Self {
        Self::new()
    }
}

impl VhidMouseState {
    pub const fn new() -> Self {
        Self {
            hdr: VhidHeader::new(),
            buttons: 0,
            scroll: [0; 2],
            multiplier: [1; 2],
        }
    }

    pub fn reset(&mut self) {
        self.hdr.reset();
        self.buttons = 0;
        self.scroll = [0; 2];
        self.multiplier = [1; 2];
    }

    pub fn encode_relative(
        buttons: u8,
        x: i16,
        y: i16,
        wheel: i8,
        pan: i8,
    ) -> [u8; MOUSE_RELATIVE_REPORT_BYTES] {
        let [xl, xh] = x.to_le_bytes();
        let [yl, yh] = y.to_le_bytes();
        [
            MOUSE_RELATIVE_REPORT_ID,
            buttons,
            xl,
            xh,
            yl,
            yh,
            wheel as u8,
            pan as u8,
        ]
    }

    pub fn encode_absolute(x: u16, y: u16) -> [u8; MOUSE_ABSOLUTE_REPORT_BYTES] {
        let [xl, xh] = x.to_le_bytes();
        let [yl, yh] = y.to_le_bytes();
        [MOUSE_ABSOLUTE_REPORT_ID, 0, xl, xh, yl, yh]
    }

    fn push_relative_motion(&mut self, dx: i32, dy: i32) {
        // Bound per-submit travel and widen arithmetic to i64 so extreme IOCTL deltas
        // cannot overflow i32 or spin ~65k iterations under `state_lock`.
        const MAX_TOTAL_DELTA: i64 = 32_767 * 4;
        let mut dx = i64::from(dx).clamp(-MAX_TOTAL_DELTA, MAX_TOTAL_DELTA);
        let mut dy = i64::from(dy).clamp(-MAX_TOTAL_DELTA, MAX_TOTAL_DELTA);
        while dx != 0 || dy != 0 {
            if let Some(tail) = self
                .hdr
                .queue
                .tail_coalescable_mut(MOUSE_RELATIVE_REPORT_ID)
            {
                let cur_x = i64::from(i16::from_le_bytes([tail.data[2], tail.data[3]]));
                let cur_y = i64::from(i16::from_le_bytes([tail.data[4], tail.data[5]]));
                let nx = (cur_x + dx).clamp(-32_767, 32_767);
                let ny = (cur_y + dy).clamp(-32_767, 32_767);
                dx -= nx - cur_x;
                dy -= ny - cur_y;
                tail.data[2..4].copy_from_slice(&(nx as i16).to_le_bytes());
                tail.data[4..6].copy_from_slice(&(ny as i16).to_le_bytes());
                if dx == 0 && dy == 0 {
                    return;
                }
            }
            let sx = dx.clamp(-32_767, 32_767);
            let sy = dy.clamp(-32_767, 32_767);
            dx -= sx;
            dy -= sy;
            let r = Self::encode_relative(self.buttons, sx as i16, sy as i16, 0, 0);
            self.hdr.queue.push(&r, MOUSE_RELATIVE_REPORT_ID, true);
        }
    }

    fn push_scroll(&mut self, amount: i16, horizontal: bool) {
        let axis = usize::from(horizontal);
        let step = MOUSE_NOTCH / self.multiplier[axis].max(1);
        self.scroll[axis] += i32::from(amount);
        let mut steps = self.scroll[axis] / step;
        self.scroll[axis] -= steps * step;
        let byte_idx = if horizontal { 7 } else { 6 };
        while steps != 0 {
            if let Some(tail) = self
                .hdr
                .queue
                .tail_coalescable_mut(MOUSE_RELATIVE_REPORT_ID)
            {
                let cur = tail.data[byte_idx] as i8;
                let total = (i32::from(cur) + steps).clamp(-127, 127);
                let delta = total - i32::from(cur);
                if delta != 0 {
                    tail.data[byte_idx] = total as i8 as u8;
                    steps -= delta;
                    if steps == 0 {
                        return;
                    }
                }
            }
            let chunk = steps.clamp(-127, 127);
            steps -= chunk;
            let (w, p) = if horizontal {
                (0i8, chunk as i8)
            } else {
                (chunk as i8, 0i8)
            };
            let r = Self::encode_relative(self.buttons, 0, 0, w, p);
            self.hdr.queue.push(&r, MOUSE_RELATIVE_REPORT_ID, true);
        }
    }

    pub fn apply(&mut self, req: &VhidMouseSubmitRequest) -> Result<(), DriverStatus> {
        let known = vhid_mouse_flags::RELATIVE
            | vhid_mouse_flags::ABSOLUTE
            | vhid_mouse_flags::BUTTON
            | vhid_mouse_flags::WHEEL
            | vhid_mouse_flags::PAN
            | vhid_mouse_flags::WAKE_CURSOR
            | vhid_mouse_flags::RELEASE_ALL;
        if req.flags == 0 || (req.flags & !known) != 0 {
            return Err(DriverStatus::InvalidParameter);
        }
        if (req.flags & vhid_mouse_flags::RELEASE_ALL) != 0 {
            if self.buttons != 0 {
                self.buttons = 0;
                let r = Self::encode_relative(0, 0, 0, 0, 0);
                self.hdr.queue.push(&r, MOUSE_RELATIVE_REPORT_ID, false);
            }
            self.scroll = [0; 2];
            return Ok(());
        }
        if (req.flags & vhid_mouse_flags::WAKE_CURSOR) != 0 {
            // Two distinct, non-coalesced reports (+1, 0) then (-1, 0) clear CURSOR_SUPPRESSED
            // with zero net cursor drift.
            let plus = Self::encode_relative(self.buttons, 1, 0, 0, 0);
            let minus = Self::encode_relative(self.buttons, -1, 0, 0, 0);
            self.hdr.queue.push(&plus, MOUSE_RELATIVE_REPORT_ID, false);
            self.hdr.queue.push(&minus, MOUSE_RELATIVE_REPORT_ID, false);
            return Ok(());
        }
        if (req.flags & vhid_mouse_flags::BUTTON) != 0 {
            if req.button_bit == 0 || (req.button_bit & !0x1F) != 0 || req.button_down > 1 {
                return Err(DriverStatus::InvalidParameter);
            }
            let next = if req.button_down != 0 {
                self.buttons | req.button_bit
            } else {
                self.buttons & !req.button_bit
            };
            if next != self.buttons {
                self.buttons = next;
                let r = Self::encode_relative(self.buttons, 0, 0, 0, 0);
                // Discrete button edge: never coalesce with prior motion.
                self.hdr.queue.push(&r, MOUSE_RELATIVE_REPORT_ID, false);
            }
        }
        if (req.flags & vhid_mouse_flags::ABSOLUTE) != 0 {
            let x = req.x.clamp(0, i32::from(MOUSE_ABSOLUTE_MAX)) as u16;
            let y = req.y.clamp(0, i32::from(MOUSE_ABSOLUTE_MAX)) as u16;
            let r = Self::encode_absolute(x, y);
            self.hdr.queue.push(&r, MOUSE_ABSOLUTE_REPORT_ID, false);
        }
        if (req.flags & vhid_mouse_flags::RELATIVE) != 0 {
            self.push_relative_motion(req.x, req.y);
        }
        if (req.flags & vhid_mouse_flags::WHEEL) != 0 {
            self.push_scroll(req.wheel, false);
        }
        if (req.flags & vhid_mouse_flags::PAN) != 0 {
            self.push_scroll(req.pan, true);
        }
        Ok(())
    }

    pub fn get_feature(&self, report_id: u8, out: &mut [u8]) -> Result<usize, DriverStatus> {
        if report_id != MOUSE_MULTIPLIER_FEATURE_ID {
            return Err(DriverStatus::InvalidDeviceRequest);
        }
        if out.len() < 2 {
            return Err(DriverStatus::BufferTooSmall);
        }
        let wheel = u8::from(self.multiplier[0] > 1);
        let pan = u8::from(self.multiplier[1] > 1);
        out[0] = MOUSE_MULTIPLIER_FEATURE_ID;
        out[1] = wheel | (pan << 2);
        Ok(2)
    }

    pub fn set_feature(&mut self, report_id: u8, data: &[u8]) -> DriverStatus {
        if report_id != MOUSE_MULTIPLIER_FEATURE_ID {
            return DriverStatus::InvalidDeviceRequest;
        }
        let bits = if data.len() >= 2 && data[0] == MOUSE_MULTIPLIER_FEATURE_ID {
            data[1]
        } else if data.len() == 1 {
            data[0]
        } else {
            return DriverStatus::InvalidParameter;
        };
        let multi = |v: u8| if v != 0 { MOUSE_WHEEL_MULTIPLIER } else { 1 };
        self.multiplier = [multi(bits & 0x03), multi((bits >> 2) & 0x03)];
        DriverStatus::Success
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PtpFinger {
    client: u32,
    x: u16,
    y: u16,
}

/// Portable state for the first-party VHF Windows Precision Touchpad child.
#[derive(Clone, Debug)]
pub struct VhidTouchpadState {
    pub hdr: VhidHeader,
    pub size_mm: (u16, u16),
    pub extent: (u16, u16),
    pub descriptor: [u8; PTP_DESCRIPTOR_LEN],
    slots: [Option<PtpFinger>; PTP_MAX_CONTACTS],
    button: bool,
    pub input_mode: u8,
    pub surface: bool,
    pub buttons_enabled: bool,
    pub early_contacts: u32,
    last_scan: Option<u16>,
}

impl Default for VhidTouchpadState {
    fn default() -> Self {
        Self::new()
    }
}

impl VhidTouchpadState {
    pub const fn new() -> Self {
        let extent = touchpad_extent(0, 0);
        Self {
            hdr: VhidHeader::new(),
            size_mm: (0, 0),
            extent,
            descriptor: ptp_report_descriptor(0, 0),
            slots: [None; PTP_MAX_CONTACTS],
            button: false,
            input_mode: 0,
            surface: true,
            buttons_enabled: true,
            early_contacts: 0,
            last_scan: None,
        }
    }

    pub fn configure(&mut self, width_mm: u16, height_mm: u16) {
        self.size_mm = (width_mm, height_mm);
        self.extent = touchpad_extent(width_mm, height_mm);
        self.descriptor = ptp_report_descriptor(self.extent.0 / 10, self.extent.1 / 10);
        self.slots = [None; PTP_MAX_CONTACTS];
        self.button = false;
        self.input_mode = 0;
        self.surface = true;
        self.buttons_enabled = true;
        self.early_contacts = 0;
        self.last_scan = None;
    }

    pub fn reset(&mut self) {
        self.hdr.reset();
        self.slots = [None; PTP_MAX_CONTACTS];
        self.button = false;
        self.input_mode = 0;
        self.surface = true;
        self.buttons_enabled = true;
        self.early_contacts = 0;
        self.last_scan = None;
    }

    pub const fn active(&self) -> bool {
        self.input_mode == PTP_INPUT_MODE_TOUCHPAD
    }

    pub fn status(&self) -> VhidTouchpadStatusResponse {
        VhidTouchpadStatusResponse {
            header: RequestHeader::new(VhidTouchpadStatusResponse::WIRE_SIZE as u32),
            input_mode: self.input_mode,
            surface: u8::from(self.surface),
            buttons: u8::from(self.buttons_enabled),
            active: u8::from(self.active()),
            early_contacts: self.early_contacts,
        }
    }

    fn scale(norm: u16, max: u16) -> u16 {
        ((u32::from(norm) * u32::from(max) + 32767) / 65535) as u16
    }

    pub fn apply(&mut self, req: &VhidTouchpadSubmitRequest) -> Result<bool, DriverStatus> {
        if usize::from(req.contact_count) > VHID_MAX_TOUCHPAD_CONTACTS || req.reserved != 0 {
            return Err(DriverStatus::InvalidParameter);
        }
        let mut lifted: [Option<(usize, PtpFinger, bool)>; PTP_MAX_CONTACTS] =
            [None; PTP_MAX_CONTACTS];
        let mut lifted_len = 0usize;

        if (req.flags & vhid_touchpad_flags::RELEASE_ALL) != 0 {
            for slot in 0..PTP_MAX_CONTACTS {
                if let Some(finger) = self.slots[slot].take() {
                    lifted[lifted_len] = Some((slot, finger, false));
                    lifted_len += 1;
                }
            }
        } else {
            let count = usize::from(req.contact_count);
            for contact in &req.contacts[..count] {
                let existing = self
                    .slots
                    .iter()
                    .position(|s| s.is_some_and(|f| f.client == contact.id));
                match contact.event {
                    1 | 3 => {
                        let finger = PtpFinger {
                            client: contact.id,
                            x: Self::scale(contact.x, self.extent.0),
                            y: Self::scale(contact.y, self.extent.1),
                        };
                        let slot = existing.or_else(|| {
                            (0..PTP_MAX_CONTACTS).find(|&s| {
                                self.slots[s].is_none()
                                    && !lifted[..lifted_len]
                                        .iter()
                                        .any(|l| l.is_some_and(|(ls, _, _)| ls == s))
                            })
                        });
                        if let Some(s) = slot {
                            self.slots[s] = Some(finger);
                        }
                    }
                    2 | 4 => {
                        if let Some(s) = existing {
                            let mut finger = self.slots[s].take().unwrap();
                            if contact.event == 2 {
                                finger.x = Self::scale(contact.x, self.extent.0);
                                finger.y = Self::scale(contact.y, self.extent.1);
                            }
                            if lifted_len < PTP_MAX_CONTACTS {
                                lifted[lifted_len] = Some((s, finger, contact.event == 2));
                                lifted_len += 1;
                            }
                        }
                    }
                    7 => {
                        for s in 0..PTP_MAX_CONTACTS {
                            if let Some(finger) = self.slots[s].take()
                                && lifted_len < PTP_MAX_CONTACTS
                            {
                                lifted[lifted_len] = Some((s, finger, false));
                                lifted_len += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let button = if (req.flags & vhid_touchpad_flags::RELEASE_ALL) != 0 {
            false
        } else {
            (req.buttons & 1) != 0
        };
        let button_changed = button != self.button;
        self.button = button;

        if !self.active() {
            self.early_contacts = self
                .early_contacts
                .saturating_add(u32::from(req.contact_count));
            return Ok(false);
        }
        if req.contact_count == 0
            && (req.flags & vhid_touchpad_flags::RELEASE_ALL) == 0
            && !button_changed
        {
            return Ok(false);
        }

        let mut report = [0u8; PTP_TOUCH_REPORT_BYTES];
        report[0] = PTP_TOUCH_ID;
        let mut count = 0usize;
        if self.surface {
            for entry in lifted[..lifted_len].iter().flatten() {
                if count >= PTP_MAX_CONTACTS {
                    break;
                }
                let (slot, finger, confident) = *entry;
                let at = 1 + count * 5;
                report[at] = u8::from(confident) | ((slot as u8) << 2);
                report[at + 1..at + 3].copy_from_slice(&finger.x.to_le_bytes());
                report[at + 3..at + 5].copy_from_slice(&finger.y.to_le_bytes());
                count += 1;
            }
            for (slot, maybe) in self.slots.iter().enumerate() {
                if count >= PTP_MAX_CONTACTS {
                    break;
                }
                if let Some(finger) = *maybe {
                    let at = 1 + count * 5;
                    report[at] = 1 | (1 << 1) | ((slot as u8) << 2);
                    report[at + 1..at + 3].copy_from_slice(&finger.x.to_le_bytes());
                    report[at + 3..at + 5].copy_from_slice(&finger.y.to_le_bytes());
                    count += 1;
                }
            }
        }
        if count == 0 && !(button_changed && self.buttons_enabled) {
            return Ok(false);
        }
        let mut scan = req.scan_time;
        if self.last_scan == Some(scan) {
            scan = scan.wrapping_add(1);
        }
        self.last_scan = Some(scan);

        let at = 1 + PTP_MAX_CONTACTS * 5;
        report[at..at + 2].copy_from_slice(&scan.to_le_bytes());
        report[at + 2] = count as u8;
        report[at + 3] = u8::from(self.buttons_enabled && self.button);
        self.hdr.queue.push(&report, PTP_TOUCH_ID, false);
        Ok(true)
    }

    pub fn get_feature(&self, report_id: u8, out: &mut [u8]) -> Result<usize, DriverStatus> {
        match report_id {
            PTP_CAPABILITIES_ID => {
                if out.len() < 2 {
                    return Err(DriverStatus::BufferTooSmall);
                }
                out[0] = PTP_CAPABILITIES_ID;
                out[1] = PTP_MAX_CONTACTS as u8;
                Ok(2)
            }
            PTP_CERTIFICATION_ID => {
                let len = 1 + PTP_CERTIFICATION_BLOB.len();
                if out.len() < len {
                    return Err(DriverStatus::BufferTooSmall);
                }
                out[0] = PTP_CERTIFICATION_ID;
                out[1..len].copy_from_slice(&PTP_CERTIFICATION_BLOB);
                Ok(len)
            }
            PTP_INPUT_MODE_ID => {
                if out.len() < 2 {
                    return Err(DriverStatus::BufferTooSmall);
                }
                out[0] = PTP_INPUT_MODE_ID;
                out[1] = self.input_mode;
                Ok(2)
            }
            PTP_FUNCTION_SWITCH_ID => {
                if out.len() < 2 {
                    return Err(DriverStatus::BufferTooSmall);
                }
                out[0] = PTP_FUNCTION_SWITCH_ID;
                out[1] = u8::from(self.surface) | (u8::from(self.buttons_enabled) << 1);
                Ok(2)
            }
            _ => Err(DriverStatus::InvalidDeviceRequest),
        }
    }

    pub fn set_feature(&mut self, report_id: u8, data: &[u8]) -> DriverStatus {
        let value = if data.len() >= 2 && data[0] == report_id {
            data[1]
        } else if data.len() == 1 {
            data[0]
        } else {
            return DriverStatus::InvalidParameter;
        };
        match report_id {
            PTP_INPUT_MODE_ID => {
                self.input_mode = value;
                if !self.active() {
                    self.hdr.queue.clear_pending();
                }
                DriverStatus::Success
            }
            PTP_FUNCTION_SWITCH_ID => {
                self.surface = (value & 1) != 0;
                self.buttons_enabled = (value & 2) != 0;
                DriverStatus::Success
            }
            _ => DriverStatus::InvalidDeviceRequest,
        }
    }
}

/// Container for all three first-party HID input endpoints inside [`super::DeviceState`].
#[derive(Clone, Debug, Default)]
pub struct VhidEndpoints {
    pub keyboard: VhidKeyboardState,
    pub mouse: VhidMouseState,
    pub touchpad: VhidTouchpadState,
}

impl VhidEndpoints {
    pub const fn new() -> Self {
        Self {
            keyboard: VhidKeyboardState::new(),
            mouse: VhidMouseState::new(),
            touchpad: VhidTouchpadState::new(),
        }
    }

    pub fn header(&self, kind: VhidKind) -> &VhidHeader {
        match kind {
            VhidKind::Keyboard => &self.keyboard.hdr,
            VhidKind::Mouse => &self.mouse.hdr,
            VhidKind::Touchpad => &self.touchpad.hdr,
        }
    }

    pub fn header_mut(&mut self, kind: VhidKind) -> &mut VhidHeader {
        match kind {
            VhidKind::Keyboard => &mut self.keyboard.hdr,
            VhidKind::Mouse => &mut self.mouse.hdr,
            VhidKind::Touchpad => &mut self.touchpad.hdr,
        }
    }

    pub fn reset_kind(&mut self, kind: VhidKind) {
        match kind {
            VhidKind::Keyboard => self.keyboard.reset(),
            VhidKind::Mouse => self.mouse.reset(),
            VhidKind::Touchpad => self.touchpad.reset(),
        }
    }

    pub fn descriptor_bytes(&self, kind: VhidKind) -> &[u8] {
        match kind {
            VhidKind::Keyboard => vhid_input::KEYBOARD_REPORT_DESCRIPTOR,
            VhidKind::Mouse => vhid_input::MOUSE_REPORT_DESCRIPTOR,
            VhidKind::Touchpad => &self.touchpad.descriptor,
        }
    }
}

impl super::DeviceState {
    /// Begins opening a VHF Keyboard, Mouse, or Touchpad child for `owner`.
    pub fn vhid_begin_open(
        &mut self,
        owner: OwnerToken,
        kind: VhidKind,
        touchpad_dims: Option<VhidOpenTouchpadRequest>,
    ) -> Result<VhidCreatePlan, DriverStatus> {
        if owner == 0 {
            return Err(DriverStatus::InvalidParameter);
        }
        if self.stopping {
            return Err(DriverStatus::DeviceNotReady);
        }
        if !self.powered {
            return Err(DriverStatus::DevicePoweredOff);
        }
        let hdr = self.vhid.header(kind);
        let available = hdr.retired_vhf.is_none()
            && (hdr.state == SlotState::Empty
                || (hdr.state == SlotState::Lost && hdr.is_owned_by(owner)));
        if !available {
            return Err(DriverStatus::DeviceBusy);
        }
        self.vhid.reset_kind(kind);
        if kind == VhidKind::Touchpad {
            let dims = touchpad_dims.unwrap_or_default();
            self.vhid.touchpad.configure(dims.width_mm, dims.height_mm);
        }
        let hdr = self.vhid.header_mut(kind);
        hdr.owner = owner;
        hdr.state = SlotState::Starting;

        let plan = match kind {
            VhidKind::Keyboard => VhidCreatePlan {
                kind,
                vendor_id: VENDOR_ID,
                product_id: KEYBOARD_PRODUCT_ID,
                version_number: VERSION_NUMBER,
                container_id: KEYBOARD_CONTAINER_ID,
                hardware_ids_utf16: KEYBOARD_HARDWARE_IDS_UTF16,
                instance_id_utf16: KEYBOARD_INSTANCE_ID_UTF16,
                register_feature_callbacks: false,
                register_write_callback: true,
            },
            VhidKind::Mouse => VhidCreatePlan {
                kind,
                vendor_id: VENDOR_ID,
                product_id: MOUSE_PRODUCT_ID,
                version_number: VERSION_NUMBER,
                container_id: MOUSE_CONTAINER_ID,
                hardware_ids_utf16: MOUSE_HARDWARE_IDS_UTF16,
                instance_id_utf16: MOUSE_INSTANCE_ID_UTF16,
                register_feature_callbacks: true,
                register_write_callback: false,
            },
            VhidKind::Touchpad => VhidCreatePlan {
                kind,
                vendor_id: VENDOR_ID,
                product_id: TOUCHPAD_PRODUCT_ID,
                version_number: VERSION_NUMBER,
                container_id: TOUCHPAD_CONTAINER_ID,
                hardware_ids_utf16: TOUCHPAD_HARDWARE_IDS_UTF16,
                instance_id_utf16: TOUCHPAD_INSTANCE_ID_UTF16,
                register_feature_callbacks: true,
                register_write_callback: false,
            },
        };
        Ok(plan)
    }

    pub fn vhid_publish(&mut self, kind: VhidKind, vhf: VhfHandleToken) {
        self.vhid.header_mut(kind).vhf = Some(vhf);
    }

    pub fn vhid_commit_start(
        &mut self,
        kind: VhidKind,
        owner: OwnerToken,
        start_succeeded: bool,
    ) -> bool {
        let stopping = self.stopping;
        let powered = self.powered;
        let hdr = self.vhid.header_mut(kind);
        if start_succeeded
            && !stopping
            && powered
            && hdr.is_owned_by(owner)
            && hdr.state == SlotState::Starting
        {
            hdr.state = SlotState::Active;
            true
        } else {
            if hdr.is_owned_by(owner) && hdr.state == SlotState::Starting {
                hdr.state = SlotState::Stopping;
                hdr.vhf = None;
            }
            false
        }
    }

    pub fn vhid_release_starting(&mut self, kind: VhidKind, owner: OwnerToken) {
        let hdr = self.vhid.header(kind);
        if hdr.is_owned_by(owner) && matches!(hdr.state, SlotState::Starting | SlotState::Stopping)
        {
            self.vhid.reset_kind(kind);
        }
    }

    pub fn vhid_begin_close_checked(
        &mut self,
        owner: OwnerToken,
        kind: VhidKind,
    ) -> Result<Option<VhfHandleToken>, DriverStatus> {
        let hdr = self.vhid.header(kind);
        if hdr.state == SlotState::Empty {
            return Err(DriverStatus::NotFound);
        }
        if !hdr.is_owned_by(owner) {
            return Err(DriverStatus::AccessDenied);
        }
        Ok(self.vhid_begin_close_owned(owner, kind))
    }

    pub fn vhid_begin_close_owned(
        &mut self,
        owner: OwnerToken,
        kind: VhidKind,
    ) -> Option<VhfHandleToken> {
        let hdr = self.vhid.header(kind);
        if !hdr.is_owned_by(owner) || hdr.state == SlotState::Empty {
            return None;
        }
        // Clear logical held keys/buttons/fingers immediately on teardown.
        match kind {
            VhidKind::Keyboard => self.vhid.keyboard.clear_keys(),
            VhidKind::Mouse => self.vhid.mouse.buttons = 0,
            VhidKind::Touchpad => {
                self.vhid.touchpad.slots = [None; PTP_MAX_CONTACTS];
                self.vhid.touchpad.button = false;
            }
        }
        let hdr = self.vhid.header_mut(kind);
        match hdr.state {
            SlotState::Starting => {
                hdr.state = SlotState::Stopping;
                None
            }
            SlotState::Lost => {
                self.vhid.reset_kind(kind);
                None
            }
            SlotState::Active | SlotState::Stopping => {
                hdr.state = SlotState::Stopping;
                hdr.queue.clear_pending();
                hdr.vhf.take()
            }
            SlotState::Empty => None,
        }
    }

    pub fn vhid_finish_close_owned(&mut self, kind: VhidKind, owner: OwnerToken) {
        let hdr = self.vhid.header(kind);
        if hdr.is_owned_by(owner) && hdr.state == SlotState::Stopping {
            self.vhid.reset_kind(kind);
        }
    }

    pub fn vhid_begin_power_down(&mut self) -> [Option<VhfHandleToken>; 3] {
        let mut retired = [None; 3];
        for kind in VhidKind::ALL {
            let hdr = self.vhid.header_mut(kind);
            if hdr.state == SlotState::Active && hdr.vhf.is_some() {
                hdr.state = SlotState::Stopping;
                hdr.queue.clear_pending();
                retired[kind.index()] = hdr.vhf.take();
            }
        }
        retired
    }

    pub fn vhid_finish_power_down(&mut self, retired: &[Option<VhfHandleToken>; 3]) {
        for kind in VhidKind::ALL {
            if retired[kind.index()].is_some()
                && self.vhid.header(kind).state == SlotState::Stopping
            {
                let owner = self.vhid.header(kind).owner;
                self.vhid.reset_kind(kind);
                let hdr = self.vhid.header_mut(kind);
                hdr.owner = owner;
                hdr.state = SlotState::Lost;
            }
        }
    }

    pub fn vhid_begin_stop_all(&mut self) -> [Option<VhfHandleToken>; 3] {
        let mut handles = [None; 3];
        for kind in VhidKind::ALL {
            let state = self.vhid.header(kind).state;
            match state {
                SlotState::Active | SlotState::Starting => {
                    let hdr = self.vhid.header_mut(kind);
                    hdr.state = SlotState::Stopping;
                    hdr.queue.clear_pending();
                    handles[kind.index()] = hdr.vhf.take();
                }
                SlotState::Stopping => {
                    let hdr = self.vhid.header_mut(kind);
                    hdr.queue.clear_pending();
                    let taken = hdr.vhf.take();
                    if taken.is_none() && hdr.retired_vhf.is_none() {
                        self.vhid.reset_kind(kind);
                    }
                    handles[kind.index()] = taken;
                }
                SlotState::Lost => {
                    self.vhid.reset_kind(kind);
                }
                SlotState::Empty => {}
            }
        }
        handles
    }

    pub fn vhid_finish_stop(&mut self, kind: VhidKind) {
        self.vhid.reset_kind(kind);
    }

    pub fn vhid_submit_keyboard(
        &mut self,
        owner: OwnerToken,
        req: &VhidKeyboardSubmitRequest,
    ) -> Result<Option<VhidPendingSubmit>, DriverStatus> {
        let stopping = self.stopping;
        let powered = self.powered;
        let hdr = &self.vhid.keyboard.hdr;
        if hdr.state == SlotState::Empty
            || !hdr.is_owned_by(owner)
            || stopping
            || !powered
            || hdr.state != SlotState::Active
            || hdr.vhf.is_none()
        {
            return Err(hdr.inactive_status(owner));
        }
        let changed = self.vhid.keyboard.apply(req)?;
        if !changed {
            return Ok(None);
        }
        Ok(self.vhid.keyboard.hdr.take_pending(VhidKind::Keyboard))
    }

    pub fn vhid_submit_mouse(
        &mut self,
        owner: OwnerToken,
        req: &VhidMouseSubmitRequest,
    ) -> Result<Option<VhidPendingSubmit>, DriverStatus> {
        let stopping = self.stopping;
        let powered = self.powered;
        let hdr = &self.vhid.mouse.hdr;
        if hdr.state == SlotState::Empty
            || !hdr.is_owned_by(owner)
            || stopping
            || !powered
            || hdr.state != SlotState::Active
            || hdr.vhf.is_none()
        {
            return Err(hdr.inactive_status(owner));
        }
        self.vhid.mouse.apply(req)?;
        Ok(self.vhid.mouse.hdr.take_pending(VhidKind::Mouse))
    }

    pub fn vhid_submit_touchpad(
        &mut self,
        owner: OwnerToken,
        req: &VhidTouchpadSubmitRequest,
    ) -> Result<Option<VhidPendingSubmit>, DriverStatus> {
        let stopping = self.stopping;
        let powered = self.powered;
        let hdr = &self.vhid.touchpad.hdr;
        if hdr.state == SlotState::Empty
            || !hdr.is_owned_by(owner)
            || stopping
            || !powered
            || hdr.state != SlotState::Active
            || hdr.vhf.is_none()
        {
            return Err(hdr.inactive_status(owner));
        }
        let queued = self.vhid.touchpad.apply(req)?;
        if !queued {
            return Ok(None);
        }
        Ok(self.vhid.touchpad.hdr.take_pending(VhidKind::Touchpad))
    }

    pub fn vhid_query_touchpad(
        &self,
        owner: OwnerToken,
    ) -> Result<VhidTouchpadStatusResponse, DriverStatus> {
        let hdr = &self.vhid.touchpad.hdr;
        if hdr.state == SlotState::Empty {
            return Err(DriverStatus::NotFound);
        }
        if !hdr.is_owned_by(owner) {
            return Err(DriverStatus::AccessDenied);
        }
        Ok(self.vhid.touchpad.status())
    }

    pub fn vhid_on_ready(&mut self, kind: VhidKind) -> Option<VhidPendingSubmit> {
        let stopping = self.stopping;
        let powered = self.powered;
        let hdr = self.vhid.header_mut(kind);
        if !hdr.accepts_vhf_callbacks(stopping, powered) {
            return None;
        }
        hdr.queue.set_ready();
        hdr.take_pending(kind)
    }

    /// Finishes one in-flight report write. A failed write (the child was removed or never
    /// started, e.g. a PnP restart still in flight after a driver reinstall) transitions the slot
    /// to `SlotState::Stopping` and returns its handle for deletion: the next submit then errors
    /// back to the host (which falls back to SendInput), concurrent opens stay blocked with
    /// `DeviceBusy` until `VhfDelete` completes (`vhid_finish_retire`), and the next open
    /// recreates the child without colliding on the static `InstanceID`.
    ///
    /// When `defer_delete` is `true` (`EvtVhfReady` callback path), the handle is recorded in
    /// `hdr.retired_vhf` under `state_lock` so the next PASSIVE-level drain deletes it before
    /// transitioning `Stopping -> Empty`.
    pub fn vhid_submit_finish(
        &mut self,
        kind: VhidKind,
        vhf: VhfHandleToken,
        submitted: bool,
        defer_delete: bool,
    ) -> Option<VhfHandleToken> {
        let stopping = self.stopping;
        let powered = self.powered;
        {
            let hdr = self.vhid.header_mut(kind);
            if (hdr.vhf == Some(vhf) || hdr.vhf.is_none()) && hdr.submits_in_flight > 0 {
                hdr.submits_in_flight -= 1;
            }
        }
        if submitted {
            return None;
        }
        let hdr = self.vhid.header(kind);
        if hdr.accepts_vhf_callbacks(stopping, powered) && hdr.vhf == Some(vhf) {
            let hdr = self.vhid.header_mut(kind);
            hdr.state = SlotState::Stopping;
            hdr.queue.clear_pending();
            let token = hdr.vhf.take();
            if defer_delete {
                hdr.retired_vhf = token;
            }
            token
        } else {
            None
        }
    }

    /// Takes any VHID handles retired on the `EvtVhfReady` callback path for PASSIVE-level
    /// deletion while keeping each slot in `SlotState::Stopping` until `vhid_finish_retire`.
    pub fn vhid_take_retired(&mut self) -> [Option<VhfHandleToken>; 3] {
        let mut retired = [None; 3];
        for kind in VhidKind::ALL {
            retired[kind.index()] = self.vhid.header_mut(kind).retired_vhf.take();
        }
        retired
    }

    /// Completes `Stopping -> Empty` after `VhfDelete` returns for a retired VHID handle.
    pub fn vhid_finish_retire(&mut self, kind: VhidKind) {
        let hdr = self.vhid.header(kind);
        if hdr.state == SlotState::Stopping && hdr.vhf.is_none() && hdr.retired_vhf.is_none() {
            self.vhid.reset_kind(kind);
        }
    }

    pub fn vhid_on_get_input_report(
        &self,
        kind: VhidKind,
        report_id: u8,
        out: &mut [u8],
    ) -> Result<usize, DriverStatus> {
        if !self
            .vhid
            .header(kind)
            .accepts_vhf_callbacks(self.stopping, self.powered)
        {
            return Err(DriverStatus::DeviceNotReady);
        }
        match kind {
            VhidKind::Keyboard => {
                if report_id == CONSUMER_REPORT_ID {
                    if out.len() < CONSUMER_REPORT_BYTES {
                        return Err(DriverStatus::BufferTooSmall);
                    }
                    let r = self.vhid.keyboard.encode_consumer_report();
                    out[..CONSUMER_REPORT_BYTES].copy_from_slice(&r);
                    Ok(CONSUMER_REPORT_BYTES)
                } else if report_id == 0 || report_id == KEYBOARD_REPORT_ID {
                    if out.len() < KEYBOARD_REPORT_BYTES {
                        return Err(DriverStatus::BufferTooSmall);
                    }
                    let r = self.vhid.keyboard.encode_keyboard_report();
                    out[..KEYBOARD_REPORT_BYTES].copy_from_slice(&r);
                    Ok(KEYBOARD_REPORT_BYTES)
                } else {
                    Err(DriverStatus::InvalidDeviceRequest)
                }
            }
            VhidKind::Mouse => {
                if report_id == MOUSE_ABSOLUTE_REPORT_ID {
                    if out.len() < MOUSE_ABSOLUTE_REPORT_BYTES {
                        return Err(DriverStatus::BufferTooSmall);
                    }
                    let r = VhidMouseState::encode_absolute(0, 0);
                    out[..MOUSE_ABSOLUTE_REPORT_BYTES].copy_from_slice(&r);
                    Ok(MOUSE_ABSOLUTE_REPORT_BYTES)
                } else if report_id == 0 || report_id == MOUSE_RELATIVE_REPORT_ID {
                    if out.len() < MOUSE_RELATIVE_REPORT_BYTES {
                        return Err(DriverStatus::BufferTooSmall);
                    }
                    let r = VhidMouseState::encode_relative(self.vhid.mouse.buttons, 0, 0, 0, 0);
                    out[..MOUSE_RELATIVE_REPORT_BYTES].copy_from_slice(&r);
                    Ok(MOUSE_RELATIVE_REPORT_BYTES)
                } else {
                    Err(DriverStatus::InvalidDeviceRequest)
                }
            }
            VhidKind::Touchpad => {
                if report_id != 0 && report_id != PTP_TOUCH_ID {
                    return Err(DriverStatus::InvalidDeviceRequest);
                }
                if out.len() < PTP_TOUCH_REPORT_BYTES {
                    return Err(DriverStatus::BufferTooSmall);
                }
                out[..PTP_TOUCH_REPORT_BYTES].fill(0);
                out[0] = PTP_TOUCH_ID;
                Ok(PTP_TOUCH_REPORT_BYTES)
            }
        }
    }

    pub fn vhid_on_get_feature(
        &self,
        kind: VhidKind,
        report_id: u8,
        out: &mut [u8],
    ) -> Result<usize, DriverStatus> {
        if !self
            .vhid
            .header(kind)
            .accepts_vhf_callbacks(self.stopping, self.powered)
        {
            return Err(DriverStatus::DeviceNotReady);
        }
        match kind {
            VhidKind::Mouse => self.vhid.mouse.get_feature(report_id, out),
            VhidKind::Touchpad => self.vhid.touchpad.get_feature(report_id, out),
            VhidKind::Keyboard => Err(DriverStatus::InvalidDeviceRequest),
        }
    }

    pub fn vhid_on_set_feature(
        &mut self,
        kind: VhidKind,
        report_id: u8,
        data: &[u8],
    ) -> DriverStatus {
        if !self
            .vhid
            .header(kind)
            .accepts_vhf_callbacks(self.stopping, self.powered)
        {
            return DriverStatus::DeviceNotReady;
        }
        match kind {
            VhidKind::Mouse => self.vhid.mouse.set_feature(report_id, data),
            VhidKind::Touchpad => self.vhid.touchpad.set_feature(report_id, data),
            VhidKind::Keyboard => DriverStatus::InvalidDeviceRequest,
        }
    }

    pub fn vhid_on_write_report(
        &mut self,
        kind: VhidKind,
        report_id: u8,
        data: &[u8],
    ) -> DriverStatus {
        if !self
            .vhid
            .header(kind)
            .accepts_vhf_callbacks(self.stopping, self.powered)
        {
            return DriverStatus::DeviceNotReady;
        }
        match kind {
            VhidKind::Keyboard if report_id == KEYBOARD_REPORT_ID => {
                if data.len() >= 2 && data[0] == KEYBOARD_REPORT_ID {
                    self.vhid.keyboard.leds = data[1] & 0x1F;
                } else if data.len() == 1 {
                    self.vhid.keyboard.leds = data[0] & 0x1F;
                }
                DriverStatus::Success
            }
            _ => DriverStatus::InvalidDeviceRequest,
        }
    }
}

#[cfg(test)]
mod mouse_motion_bounds_tests {
    use super::*;

    #[test]
    fn extreme_relative_motion_does_not_overflow_or_spin() {
        let mut mouse = VhidMouseState::new();
        mouse.push_relative_motion(100, -100);
        mouse.push_relative_motion(i32::MAX, i32::MIN);
        assert!(mouse.hdr.queue.len() <= 5);
    }
}
